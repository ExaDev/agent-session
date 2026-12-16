//! Append-only JSONL stream frames matching `agent-session-stream.schema.json`.

use crate::entry::SessionEntry;
use crate::extension::ExtensionDeclarationMap;
use crate::names::HarnessName;
use crate::types::{
    ExecutionStream, ExternalArtifact, SessionMetadata, SyncCursor, TunnelEnvelope,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Initial session stream header frame (`frame: "header"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HeaderFrame {
    /// Core Agent Session spec version (`"1.0.0"`).
    pub spec_version: String,
    /// Optional extension declarations active for subsequent frames.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<ExtensionDeclarationMap>,
    /// Canonical session metadata header.
    pub session: SessionMetadata,
    /// Optional RFC 3339 frame emission timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
}

/// Seven canonical JSONL stream frames sharing definitions with `agent-session.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "frame", rename_all = "snake_case")]
#[non_exhaustive]
pub enum StreamFrame {
    /// Header initialization frame (`frame: "header"`).
    Header(Box<HeaderFrame>),
    /// Declares or updates an [`ExecutionStream`] (`frame: "stream"`).
    Stream {
        /// Execution stream descriptor.
        stream: ExecutionStream,
    },
    /// Appends one canonical [`SessionEntry`] (`frame: "entry"`).
    Entry {
        /// Canonical session entry.
        entry: Box<SessionEntry>,
    },
    /// Appends an [`ExternalArtifact`] (`frame: "artifact"`).
    Artifact {
        /// Sidecar artifact payload.
        artifact: ExternalArtifact,
    },
    /// Records auxiliary harness state (`frame: "harness_state"`).
    HarnessState {
        /// Target harness identifier.
        harness: HarnessName,
        /// Validated auxiliary harness state object.
        state: Value,
    },
    /// Updates bidirectional delta sync cursor (`frame: "cursor"`).
    Cursor {
        /// Bound harness identifier.
        harness: HarnessName,
        /// Updated cursor watermark.
        cursor: SyncCursor,
        /// Optional RFC 3339 update timestamp.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        updated_at: Option<String>,
    },
    /// Appends a lossless [`TunnelEnvelope`] (`frame: "tunnel_envelope"`).
    TunnelEnvelope {
        /// Lossless tunnel container.
        envelope: TunnelEnvelope,
    },
}

impl StreamFrame {
    /// Returns the `"frame"` discriminator string for this frame.
    #[must_use]
    pub const fn frame_kind(&self) -> &'static str {
        match self {
            Self::Header(_) => "header",
            Self::Stream { .. } => "stream",
            Self::Entry { .. } => "entry",
            Self::Artifact { .. } => "artifact",
            Self::HarnessState { .. } => "harness_state",
            Self::Cursor { .. } => "cursor",
            Self::TunnelEnvelope { .. } => "tunnel_envelope",
        }
    }
}
