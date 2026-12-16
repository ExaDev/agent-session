//! Common codec I/O container types, JSONL bounded parsing with `IncompleteTail`,
//! deterministic digests, and tunnel unwrapping helpers.

use agent_session_core::stream::IncompleteTail;
use agent_session_core::unpack_tunnel_envelope;
use agent_session_schema::{
    AgentSession, ClaudeCodeHarnessState, CodexHarnessState, CustomData, EntryOrigin, Error,
    FidelityReport, HarnessName, PiHarnessState, ResourceLimits, SessionEntry, StringOrObject,
    TUNNEL_ENVELOPE_CUSTOM_TYPE, check_json_limits,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

/// Helper alias re-exported internally for optional JSON object maps.
pub(crate) type JsonMap = Map<String, Value>;

/// Result returned by sans-I/O native transcript/DB decoders (`decode_*`).
#[derive(Debug, Clone, PartialEq)]
pub struct CodecDecodeOutput {
    /// Decoded canonical [`AgentSession`] document.
    pub session: AgentSession,
    /// Present when streaming JSONL ended mid-line without a terminating newline (`\n`).
    pub incomplete_tail: Option<IncompleteTail>,
}

/// Result returned by sans-I/O native encoders (`encode_*`).
#[derive(Debug, Clone, PartialEq)]
pub struct CodecEncodeOutput<T> {
    /// Encoded harness-native in-memory bundle.
    pub native: T,
    /// Fidelity mode and degradation notices emitted while projecting into target harness.
    pub fidelity_report: FidelityReport,
}

/// Subagent rollout bundle decoded/encoded alongside a parent Codex rollout.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CodexSubagentRollout {
    /// Child stream identifier (`subagent-*`).
    pub stream_id: String,
    /// Rollout thread identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout_id: Option<String>,
    /// Parent hierarchical Codex agent path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_path: Option<String>,
    /// Agent role (`explorer`, `reviewer`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Agent nickname.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    /// Entry ID in parent stream that spawned this rollout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by_entry_id: Option<String>,
    /// Tool call ID that spawned this rollout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by_tool_call_id: Option<String>,
    /// Complete JSONL rollout text for this subagent.
    pub rollout_jsonl: String,
}

/// Pure in-memory native representation of an OpenAI Codex session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CodexNativeBundle {
    /// UTF-8 contents of `rollout-*.jsonl` (decompressed if originally `.jsonl.zst`).
    pub rollout_jsonl: String,
    /// True if stored on disk with Zstandard compression (`.jsonl.zst`).
    pub compressed_zst: bool,
    /// Native Codex thread/rollout ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout_id: Option<String>,
    /// Native persistence path string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Originating workspace path fallback when absent from `session_meta`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Persistence history mode (`save_all`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_mode: Option<String>,
    /// Optional `state_5.sqlite` `threads` row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_db_thread: Option<JsonMap>,
    /// Optional `thread_history_1.sqlite` projection metadata row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_history_projection_state: Option<JsonMap>,
    /// Correlated rows from `session_index.jsonl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_index_entries: Option<Vec<JsonMap>>,
    /// Nested child rollout transcripts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagent_rollouts: Vec<CodexSubagentRollout>,
}

/// Subagent JSONL transcript + optional `.meta.json` sidecar for Claude Code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ClaudeSubagentTranscript {
    /// Agent identifier (`a0123...`).
    pub agent_id: String,
    /// Subagent raw JSONL text (`agent-<id>.jsonl`).
    pub jsonl: String,
    /// Parsed `.meta.json` sidecar metadata if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<JsonMap>,
    /// Optional parent entry ID that invoked `Agent` tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by_entry_id: Option<String>,
    /// Optional calling `toolu_*` ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by_tool_call_id: Option<String>,
}

/// Pure in-memory native representation of a Claude Code session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ClaudeCodeNativeBundle {
    /// Main UTF-8 transcript JSONL (`<uuid>.jsonl`).
    pub main_jsonl: String,
    /// Native session UUID fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    /// Native path on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Workspace working directory fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Encoded `projects/<slug>` segment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Active Claude identity ID (`AGENT_SHIM_IDENTITY_ID` attribution).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_id: Option<String>,
    /// Nested `subagents/` transcripts and `.meta.json` descriptors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub subagents: Vec<ClaudeSubagentTranscript>,
    /// Correlated `sessions-index.json` entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions_index_entry: Option<JsonMap>,
    /// Claude Desktop `local_<uuid>.json` sidecar manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_manifest: Option<JsonMap>,
    /// Workflow manifests linked under `workflows/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_manifests: Option<Vec<JsonMap>>,
    /// Backup references inside `file-history/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_history_refs: Option<Vec<StringOrObject>>,
}

/// Pure in-memory native representation of a Pi JSONL session (`v1`/`v2`/`v3`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PiNativeBundle {
    /// Main UTF-8 JSONL session transcript.
    pub main_jsonl: String,
    /// Native Pi session UUID fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    /// Native session JSONL path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Originating workspace CWD fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
}

/// Parsed newline-terminated JSONL records paired with soft EOF [`IncompleteTail`] metadata.
#[derive(Debug, Clone)]
pub struct ParsedJsonlLines {
    /// Parsed raw line text and JSON value for every complete line.
    pub lines: Vec<(String, Value)>,
    /// Number of complete bytes consumed.
    pub consumed_bytes: u64,
    /// Present when EOF ended mid-line without a terminating `\n` (empty trailing lines excluded).
    pub incomplete_tail: Option<IncompleteTail>,
}

/// Splits UTF-8 JSONL text into complete lines while capturing any unterminated trailing bytes as
/// a soft [`IncompleteTail`] watermark and enforcing [`ResourceLimits`].
pub fn parse_jsonl_lines(input: &str, limits: &ResourceLimits) -> Result<ParsedJsonlLines, Error> {
    let mut lines = Vec::new();
    let bytes = input.as_bytes();
    let mut start = 0usize;

    for (idx, &b) in bytes.iter().enumerate() {
        if b != b'\n' {
            continue;
        }
        let line_len = idx - start;
        if line_len > limits.max_frame_bytes {
            return Err(Error::resource_limit(
                "MAX_FRAME_BYTES_EXCEEDED",
                format!(
                    "JSONL line at offset {start} ({line_len} bytes) exceeds max_frame_bytes ({})",
                    limits.max_frame_bytes
                ),
            ));
        }
        let line_str = input[start..idx].trim_end_matches('\r');
        start = idx + 1;
        if line_str.trim().is_empty() {
            continue;
        }
        let val: Value = serde_json::from_str(line_str).map_err(|err| {
            Error::codec(
                "JSONL_LINE_PARSE_ERROR",
                format!("invalid JSONL record at byte offset {start}: {err}"),
            )
        })?;
        check_json_limits(&val, limits)?;
        lines.push((line_str.to_owned(), val));
    }

    let consumed_bytes = u64::try_from(start).unwrap_or(u64::MAX);
    let tail_slice = &input[start..];
    let incomplete_tail = if tail_slice.trim().is_empty() {
        None
    } else {
        if tail_slice.len() > limits.max_frame_bytes {
            return Err(Error::resource_limit(
                "MAX_FRAME_BYTES_EXCEEDED",
                format!(
                    "unterminated JSONL tail ({} bytes) exceeds max_frame_bytes ({})",
                    tail_slice.len(),
                    limits.max_frame_bytes
                ),
            ));
        }
        Some(IncompleteTail {
            offset: consumed_bytes,
            buffered_bytes: tail_slice.len(),
        })
    };

    Ok(ParsedJsonlLines {
        lines,
        consumed_bytes,
        incomplete_tail,
    })
}

pub(crate) fn sha256_short_hex(data: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data.as_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

pub(crate) fn attach_raw_line(origin: &mut EntryOrigin, raw_line: &str) {
    let mut extra = origin.extra_fields.take().unwrap_or_default();
    extra.insert("raw_line".to_owned(), Value::String(raw_line.to_owned()));
    origin.extra_fields = Some(extra);
}

pub(crate) fn serialize_entry_raw_line(origin: &EntryOrigin) -> Result<Option<String>, Error> {
    if let Some(Value::String(exact)) = origin
        .extra_fields
        .as_ref()
        .and_then(|extra| extra.get("raw_line"))
    {
        return Ok(Some(exact.clone()));
    }
    if let Some(raw) = &origin.raw {
        let encoded = serde_json::to_string(raw).map_err(|err| {
            Error::codec(
                "RAW_LINE_SERIALIZE_FAILED",
                format!("failed serializing EntryOrigin.raw line: {err}"),
            )
        })?;
        return Ok(Some(encoded));
    }
    Ok(None)
}

/// Checks whether `session` carries an embedded [`TunnelEnvelope`] (`agent-session.envelope.v1`)
/// matching `target_harness` inside a `Custom` entry, unpacking & returning the lossless source
/// document when checksum/limits pass.
pub fn extract_tunneled_session_for(
    session: &AgentSession,
    target_harness: &HarnessName,
    limits: &ResourceLimits,
) -> Result<Option<AgentSession>, Error> {
    for entry in &session.entries {
        let SessionEntry::Custom(custom) = entry else {
            continue;
        };
        if custom.custom_type != TUNNEL_ENVELOPE_CUSTOM_TYPE {
            continue;
        }
        let Some(CustomData::Tunnel(env)) = &custom.data else {
            continue;
        };
        if &env.source_harness == target_harness {
            let recovered = unpack_tunnel_envelope(env, limits)?;
            return Ok(Some(recovered));
        }
    }
    Ok(None)
}

pub(crate) fn codex_state_from_session(session: &AgentSession) -> CodexHarnessState {
    session
        .harness_state
        .as_ref()
        .and_then(|hs| hs.codex.clone())
        .unwrap_or_default()
}

pub(crate) fn claude_state_from_session(session: &AgentSession) -> ClaudeCodeHarnessState {
    session
        .harness_state
        .as_ref()
        .and_then(|hs| hs.claude_code.clone())
        .unwrap_or_default()
}

pub(crate) fn pi_state_from_session(session: &AgentSession) -> PiHarnessState {
    session
        .harness_state
        .as_ref()
        .and_then(|hs| hs.pi.clone())
        .unwrap_or_default()
}
