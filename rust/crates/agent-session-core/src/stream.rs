//! Incremental JSONL stream decoding (`IncompleteTail`), materialization, and 7-frame compaction.

use agent_session_schema::{
    AgentSession, BuiltinHarness, Error, ExecutionStream, ExternalArtifact, HarnessName,
    HarnessStateMap, HeaderFrame, ResourceLimits, SessionEntry, SessionMetadata, StreamFrame,
    SyncCursor, TunnelEnvelope, check_json_limits,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Outcome produced by feeding chunks into [`StreamDecoder`].
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedStreamBatch {
    /// Complete [`StreamFrame`]s parsed from terminated JSONL lines.
    pub frames: Vec<StreamFrame>,
    /// Soft EOF watermark describing any trailing unterminated partial line.
    pub incomplete_tail: Option<IncompleteTail>,
}

/// Soft watermark reported when streaming EOF ends mid-line without a `\n` terminator.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncompleteTail {
    /// Byte offset from the start of the decoded stream where the unterminated line begins.
    pub offset: u64,
    /// Number of buffered trailing bytes awaiting completion.
    pub buffered_bytes: usize,
}

/// Bounded streaming JSONL decoder converting byte chunks into canonical [`StreamFrame`]s.
#[derive(Debug, Clone)]
pub struct StreamDecoder {
    limits: ResourceLimits,
    buffer: Vec<u8>,
    consumed_offset: u64,
}

impl Default for StreamDecoder {
    fn default() -> Self {
        Self::new(ResourceLimits::new())
    }
}

impl StreamDecoder {
    /// Creates a new decoder bounded by `limits` (`max_frame_bytes`, `max_nesting_depth`, `max_array_length`).
    #[must_use]
    pub const fn new(limits: ResourceLimits) -> Self {
        Self {
            limits,
            buffer: Vec::new(),
            consumed_offset: 0,
        }
    }

    /// Feeds the next chunk of UTF-8 JSONL stream bytes, returning all complete frames
    /// and any soft [`IncompleteTail`] remainder without failing on truncated EOF lines.
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<DecodedStreamBatch, Error> {
        self.buffer.extend_from_slice(chunk);
        if self.buffer.len() > self.limits.max_frame_bytes && !self.buffer.contains(&b'\n') {
            return Err(Error::resource_limit(
                "MAX_FRAME_BYTES_EXCEEDED",
                format!(
                    "unterminated stream line exceeds max_frame_bytes ({})",
                    self.limits.max_frame_bytes
                ),
            ));
        }

        let mut frames = Vec::new();
        while let Some(newline_pos) = self.buffer.iter().position(|&b| b == b'\n') {
            if newline_pos > self.limits.max_frame_bytes {
                return Err(Error::resource_limit(
                    "MAX_FRAME_BYTES_EXCEEDED",
                    format!(
                        "stream line length {newline_pos} exceeds max_frame_bytes ({})",
                        self.limits.max_frame_bytes
                    ),
                ));
            }
            let line_bytes: Vec<u8> = self.buffer.drain(..=newline_pos).collect();
            self.consumed_offset = self.consumed_offset.saturating_add(line_bytes.len() as u64);

            let trimmed = std::str::from_utf8(&line_bytes)
                .map_err(|err| {
                    Error::codec(
                        "STREAM_INVALID_UTF8",
                        format!("stream frame not valid UTF-8: {err}"),
                    )
                })?
                .trim();
            if trimmed.is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(trimmed).map_err(|err| {
                Error::codec(
                    "STREAM_INVALID_JSON",
                    format!("failed parsing stream frame JSON: {err}"),
                )
            })?;
            check_json_limits(&val, &self.limits)?;
            let frame: StreamFrame = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_STREAM_FRAME",
                    format!("stream frame shape invalid: {err}"),
                )
            })?;
            frames.push(frame);
        }

        let incomplete_tail = if self.buffer.is_empty() {
            None
        } else {
            Some(IncompleteTail {
                offset: self.consumed_offset,
                buffered_bytes: self.buffer.len(),
            })
        };

        Ok(DecodedStreamBatch {
            frames,
            incomplete_tail,
        })
    }

    /// Attempts to finalize decoding at end-of-stream; succeeds cleanly if buffer is empty
    /// or returns soft [`IncompleteTail`] status without discarding buffered bytes.
    #[must_use]
    pub fn incomplete_tail(&self) -> Option<IncompleteTail> {
        if self.buffer.is_empty() {
            None
        } else {
            Some(IncompleteTail {
                offset: self.consumed_offset,
                buffered_bytes: self.buffer.len(),
            })
        }
    }
}

/// Materializes an ordered slice of [`StreamFrame`]s into a complete [`AgentSession`] document.
pub fn materialize_stream_frames(frames: &[StreamFrame]) -> Result<AgentSession, Error> {
    let mut spec_version = None;
    let mut extensions = None;
    let mut session_meta: Option<SessionMetadata> = None;
    let mut streams: BTreeMap<String, ExecutionStream> = BTreeMap::new();
    let mut entries: Vec<SessionEntry> = Vec::new();
    let mut artifacts: BTreeMap<String, ExternalArtifact> = BTreeMap::new();
    let mut harness_state_raw: Map<String, Value> = Map::new();

    for frame in frames {
        match frame {
            StreamFrame::Header(header) => {
                spec_version = Some(header.spec_version.clone());
                if header.extensions.is_some() {
                    extensions = header.extensions.clone();
                }
                session_meta = Some(header.session.clone());
            }
            StreamFrame::Stream { stream } => {
                streams.insert(stream.id.clone(), stream.clone());
            }
            StreamFrame::Entry { entry } => {
                entries.push((**entry).clone());
            }
            StreamFrame::Artifact { artifact } => {
                artifacts.insert(artifact.id.clone(), artifact.clone());
            }
            StreamFrame::HarnessState { harness, state } => {
                harness_state_raw.insert(harness.as_str().to_owned(), state.clone());
            }
            StreamFrame::Cursor {
                harness, cursor, ..
            } => {
                if let Some(meta) = &mut session_meta {
                    let map = meta.sync_cursors.get_or_insert_with(BTreeMap::new);
                    map.insert(harness.clone(), cursor.clone());
                }
            }
            StreamFrame::TunnelEnvelope { .. } => {}
            _ => {}
        }
    }

    let meta = session_meta.ok_or_else(|| {
        Error::validation("STREAM_MISSING_HEADER", "stream frames lack a header frame")
    })?;
    let stream_list: Vec<ExecutionStream> = streams.into_values().collect();
    if stream_list.is_empty() {
        return Err(Error::validation(
            "STREAM_MISSING_STREAMS",
            "stream frames declare zero ExecutionStream records",
        ));
    }

    let harness_state = if harness_state_raw.is_empty() {
        None
    } else {
        Some(
            serde_json::from_value::<HarnessStateMap>(Value::Object(harness_state_raw)).map_err(
                |err| {
                    Error::validation(
                        "INVALID_HARNESS_STATE_FRAME",
                        format!("folded harness_state failed deserialization: {err}"),
                    )
                },
            )?,
        )
    };

    Ok(AgentSession {
        schema_uri: Some(agent_session_schema::CANONICAL_SESSION_SCHEMA_ID.to_owned()),
        spec_version: spec_version.unwrap_or_else(|| agent_session_schema::SPEC_VERSION.to_owned()),
        extensions,
        session: meta,
        streams: stream_list,
        entries,
        artifacts: if artifacts.is_empty() {
            None
        } else {
            Some(artifacts.into_values().collect())
        },
        harness_state,
        fidelity_report: None,
    })
}

/// Performs atomic 7-frame stream compaction opening with `header`, folded active `stream`s,
/// folded latest `harness_state`s, latest `cursor`s, optional archived `tunnel_envelope`,
/// retained active `entry` frames, and latest `artifact`s.
pub fn compact_stream_frames(
    frames: &[StreamFrame],
    archive_tunnel: Option<TunnelEnvelope>,
) -> Result<Vec<StreamFrame>, Error> {
    let session = materialize_stream_frames(frames)?;
    let mut out = Vec::new();
    let header_ts = frames.iter().find_map(|f| match f {
        StreamFrame::Header(h) => h.timestamp.clone(),
        _ => None,
    });
    let mut header_session = session.session.clone();
    let cursors: BTreeMap<HarnessName, (SyncCursor, Option<String>)> = frames
        .iter()
        .filter_map(|f| match f {
            StreamFrame::Cursor {
                harness,
                cursor,
                updated_at,
            } => Some((harness.clone(), (cursor.clone(), updated_at.clone()))),
            _ => None,
        })
        .collect();
    if !cursors.is_empty() {
        let map = header_session
            .sync_cursors
            .get_or_insert_with(BTreeMap::new);
        for (h, (c, _)) in &cursors {
            map.insert(h.clone(), c.clone());
        }
    }

    out.push(StreamFrame::Header(Box::new(HeaderFrame {
        spec_version: session.spec_version,
        extensions: session.extensions,
        session: header_session,
        timestamp: header_ts,
    })));

    for stream in session.streams {
        out.push(StreamFrame::Stream { stream });
    }

    if let Some(hmap) = session.harness_state {
        let val = serde_json::to_value(&hmap)
            .map_err(|err| Error::validation("HARNESS_STATE_SERIALIZE_ERROR", err.to_string()))?;
        if let Value::Object(obj) = val {
            for (k, v) in obj {
                let h = if let Some(b) = BuiltinHarness::from_str_opt(&k) {
                    HarnessName::Builtin(b)
                } else {
                    HarnessName::parse(k)?
                };
                out.push(StreamFrame::HarnessState {
                    harness: h,
                    state: v,
                });
            }
        }
    }

    for (harness, (cursor, updated_at)) in cursors {
        out.push(StreamFrame::Cursor {
            harness,
            cursor,
            updated_at,
        });
    }

    let trailing_tunnel = archive_tunnel.or_else(|| {
        frames.iter().rev().find_map(|f| match f {
            StreamFrame::TunnelEnvelope { envelope } => Some(envelope.clone()),
            _ => None,
        })
    });
    if let Some(envelope) = trailing_tunnel {
        out.push(StreamFrame::TunnelEnvelope { envelope });
    }

    if let Some(arts) = session.artifacts {
        for artifact in arts {
            out.push(StreamFrame::Artifact { artifact });
        }
    }

    for entry in session.entries {
        out.push(StreamFrame::Entry {
            entry: Box::new(entry),
        });
    }

    Ok(out)
}
