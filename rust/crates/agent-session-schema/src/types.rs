//! Top-level Agent Session document, metadata, streams, artifacts, tunneling, and fidelity types.

use crate::entry::{EntryOrigin, SessionEntry};
use crate::extension::ExtensionDeclarationMap;
use crate::harness_state::HarnessStateMap;
use crate::names::{DegradationCode, HarnessName};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Canonical Agent Session IR specification version implemented by this crate.
pub const SPEC_VERSION: &str = "1.0.0";
/// Canonical raw GitHub `$id` for `agent-session.schema.json`.
pub const CANONICAL_SESSION_SCHEMA_ID: &str =
    "https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session.schema.json";
/// Canonical raw GitHub `$id` for `agent-session-stream.schema.json`.
pub const CANONICAL_STREAM_SCHEMA_ID: &str = "https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-stream.schema.json";
/// Canonical raw GitHub `$id` for `agent-session-extension.schema.json`.
pub const CANONICAL_EXTENSION_SCHEMA_ID: &str = "https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-extension.schema.json";
/// Reserved `custom_type` carrying a lossless [`TunnelEnvelope`].
pub const TUNNEL_ENVELOPE_CUSTOM_TYPE: &str = "agent-session.envelope.v1";

/// Model provider and variant reference.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelRef {
    /// Upstream provider slug (`anthropic`, `openai`, `google`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Model identifier string.
    pub model_id: String,
    /// Model reasoning/variant tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    /// Optional human-readable model label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// USD cost breakdown across token accounting buckets.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CostBreakdown {
    /// Input token cost in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_usd: Option<f64>,
    /// Output token cost in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usd: Option<f64>,
    /// Reasoning token cost in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_usd: Option<f64>,
    /// Prompt-cache read cost in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_usd: Option<f64>,
    /// Prompt-cache write cost in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_usd: Option<f64>,
    /// Aggregate USD cost.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_usd: Option<f64>,
}

/// Token and cost accounting totals.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TokenUsage {
    /// Input tokens consumed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    /// Output tokens generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    /// Reasoning tokens generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_tokens: Option<u64>,
    /// Prompt-cache read tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_tokens: Option<u64>,
    /// Prompt-cache creation tokens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_tokens: Option<u64>,
    /// Codex `cached_input_tokens` metric.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cached_input_tokens: Option<u64>,
    /// Aggregate tokens counted across buckets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_tokens: Option<u64>,
    /// Aggregate cost in USD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    /// Detailed per-bucket USD breakdown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_breakdown: Option<CostBreakdown>,
}

/// Git repository context captured for a workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct GitInfo {
    /// Checked-out branch name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Checked-out commit SHA.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha: Option<String>,
    /// Remote origin URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin_url: Option<String>,
    /// Worktree kind (`main`, `linked_worktree`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_type: Option<String>,
}

/// Workspace context associated with the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceInfo {
    /// Working directory path.
    pub cwd: String,
    /// Additional workspace root paths.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roots: Option<Vec<String>>,
    /// Project identifier slug or hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Git metadata snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git: Option<GitInfo>,
    /// Configured sandbox identifiers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandboxes: Option<Vec<String>>,
}

/// Originating harness identity and session path metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionOrigin {
    /// Originating harness name.
    pub harness: HarnessName,
    /// Native harness software version string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_version: Option<String>,
    /// Native session schema revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<String>,
    /// Execution surface (`cli`, `desktop`, `ide`, `web`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    /// Native session identifier before canonicalization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    /// Native persistence file or database path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Parent session reference string when forked from another session.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_ref: Option<String>,
    /// Unnormalized origin metadata preserved verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_metadata: Option<Map<String, Value>>,
}

/// Active cursor and runtime configuration at export/sync time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ActiveState {
    /// Active [`ExecutionStream::id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_stream_id: Option<String>,
    /// Active leaf entry identifier inside the active stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_leaf_id: Option<String>,
    /// Currently selected model reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Active agent profile name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Configured thinking/reasoning effort level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Interaction mode (`plan`, `build`, `review`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interaction_mode: Option<String>,
    /// Runtime permission/approval mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_mode: Option<String>,
    /// Current lifecycle status string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Revert metadata if workspace/session revert is active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_state: Option<Map<String, Value>>,
}

/// Subordinate provider session/thread binding recorded by orchestrators (`t3code`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderBinding {
    /// Subordinate harness identifier.
    pub harness: HarnessName,
    /// Underlying LLM provider name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// Runtime driver identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    /// Native provider instance ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_instance_id: Option<String>,
    /// Native provider session ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_session_id: Option<String>,
    /// Native provider thread ID used for deduplication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_thread_id: Option<String>,
    /// Binding health status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Bound model reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// RFC 3339 timestamp when binding updated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// Additional driver metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_metadata: Option<Map<String, Value>>,
}

/// String or integer row identifier in [`SyncCursor::native_first_row_id`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum NativeRowId {
    /// String row identifier.
    String(String),
    /// Signed integer row identifier.
    Integer(i64),
}

/// Incremental tailing and destructive-compaction watermark for one bound harness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SyncCursor {
    /// Native session or thread ID on this harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    /// Filesystem path to the bound native session artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Last synchronized canonical [`SessionEntry`] identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_canonical_entry_id: Option<String>,
    /// Append-only byte offset for JSONL files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_byte_offset: Option<u64>,
    /// Native monotonic sequence watermark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_seq: Option<u64>,
    /// Monotonic row count snapshot used to detect destructive in-place compaction (`strix`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_row_count: Option<u64>,
    /// First row identifier paired with `native_first_row_hash` for rewrite detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_first_row_id: Option<NativeRowId>,
    /// SHA-256 hash of the native first row at last cursor commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_first_row_hash: Option<String>,
    /// Incremented whenever destructive rewrite is detected without purging prior history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction_epoch: Option<u64>,
    /// RFC 3339 timestamp of last cursor advance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<String>,
}

/// Canonical session header (`AgentSession.session`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMetadata {
    /// Canonical session identifier.
    pub id: String,
    /// Human-readable session title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// URL/filesystem-friendly session slug.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
    /// RFC 3339 creation timestamp.
    pub created_at: String,
    /// RFC 3339 last-update timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// RFC 3339 archival timestamp if archived.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// Workspace directory and git context.
    pub workspace: WorkspaceInfo,
    /// Native originating harness details.
    pub origin: SessionOrigin,
    /// Active runtime state snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_state: Option<ActiveState>,
    /// Session-wide cumulative token/cost accounting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_totals: Option<TokenUsage>,
    /// Correlated orchestrator provider bindings (`t3code`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_bindings: Option<Vec<ProviderBinding>>,
    /// Per-harness synchronization cursor map keyed by harness identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sync_cursors: Option<BTreeMap<HarnessName, SyncCursor>>,
}

/// Fork origin metadata attached to branched streams.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ForkLineage {
    /// Parent stream ID from which this branch forked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_stream_id: Option<String>,
    /// Canonical entry ID immediately preceding divergence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_entry_id: Option<String>,
    /// Codex `forked_from_ordinal_exclusive` / exclusive sequence watermark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forked_from_seq_exclusive: Option<u64>,
    /// Optional git ref representing base workspace history.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_base_ref: Option<String>,
}

/// Classification of an [`ExecutionStream`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StreamKind {
    /// Primary session conversation thread.
    Main,
    /// Spawned child agent trajectory.
    Subagent,
    /// Dedicated workflow runner node.
    WorkflowAgent,
    /// Concurrent divergence / explicit branch stream.
    ForkBranch,
    /// Meta-harness orchestration step node.
    OrchestrationNode,
}

/// Execution lifecycle state of a stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StreamStatus {
    /// Queued before starting.
    Pending,
    /// Actively executing.
    Running,
    /// Paused waiting on external event.
    Waiting,
    /// Idle between turns.
    Idle,
    /// Finished cleanly.
    Completed,
    /// Explicitly stopped.
    Stopped,
    /// Exited with failure.
    Failed,
    /// Aborted unexpectedly.
    Crashed,
    /// Paused on budget cap.
    BudgetPaused,
    /// Interrupted by user/signal.
    Interrupted,
    /// Cancelled before completion.
    Canceled,
}

/// Cause of [`StreamStatus::Waiting`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum WaitKind {
    /// Waiting for interactive human user input.
    User,
    /// Waiting on subordinate agents or mailboxes.
    Agents,
    /// Stalled waiting condition detected.
    Stalled,
}

/// Represents a primary thread, subagent, fork branch, or orchestration node.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExecutionStream {
    /// Unique stream identifier within the document.
    pub id: String,
    /// Stream role category.
    pub kind: StreamKind,
    /// Owning parent stream ID if nested or forked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_stream_id: Option<String>,
    /// Canonical entry ID that spawned this stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by_entry_id: Option<String>,
    /// Tool call identifier (`spawn_agent` / `Agent`) that initiated this stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_by_tool_call_id: Option<String>,
    /// Nesting depth (`0` for root main stream).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<u64>,
    /// Optional human-readable stream name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Specialized agent role tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Coordinator nickname.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nickname: Option<String>,
    /// Codex `/root/sub` hierarchical agent path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_path: Option<String>,
    /// Current stream lifecycle status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<StreamStatus>,
    /// Waiting cause when paused.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_kind: Option<WaitKind>,
    /// Active leaf entry identifier inside this stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_leaf_id: Option<String>,
    /// Stream-scoped active model reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Fork lineage when branched.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_lineage: Option<ForkLineage>,
    /// Raw stream metadata preserved verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_metadata: Option<Map<String, Value>>,
}

/// Content encoding used inside [`ExternalArtifact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum ArtifactEncoding {
    /// UTF-8 plain text string.
    #[serde(rename = "utf-8")]
    Utf8,
    /// Base64-encoded binary bytes.
    Base64,
    /// Structured JSON object or array.
    Json,
}

/// Payload representation for an [`ExternalArtifact`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ArtifactContent {
    /// Plain text or base64 encoded payload.
    Text(String),
    /// Structured JSON object payload.
    Object(Map<String, Value>),
    /// Structured JSON array payload.
    Array(Vec<Value>),
}

/// Auxiliary sidecar file preserved verbatim (`brain/*.md`, `file-history/`, `vulnerabilities.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExternalArtifact {
    /// Unique artifact ID within the session.
    pub id: String,
    /// Sidecar classification (`brain_artifact`, `file_history`, `report`, etc.).
    pub kind: String,
    /// Path relative to the session/workspace root.
    pub relative_path: String,
    /// Optional MIME type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Payload encoding format.
    pub encoding: ArtifactEncoding,
    /// Embedded artifact content.
    pub content: ArtifactContent,
    /// Optional SHA-256 checksum hex string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Unnormalized sidecar metadata map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

/// Wire encoding used for a [`TunnelEnvelope`] container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum TunnelEncoding {
    /// Inline raw JSON object/array payload.
    #[serde(rename = "json")]
    Json,
    /// Gzipped JSON encoded as Base64 string.
    #[serde(rename = "gzip+base64")]
    GzipBase64,
}

/// Full document carried by [`TunnelEnvelope::document`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TunnelDocumentPayload {
    /// Inline uncompressed [`AgentSession`] document.
    Document(Box<AgentSession>),
    /// Gzipped+base64 string representation.
    Encoded(String),
}

/// Per-entry origins carried by [`TunnelEnvelope::entry_origins`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TunnelOriginsPayload {
    /// Inline array of preserved [`EntryOrigin`] records.
    Origins(Vec<EntryOrigin>),
    /// Gzipped+base64 string representation.
    Encoded(String),
}

/// Standardized wrapper preserving non-hub structures across `A -> Hub -> A` tunneling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TunnelEnvelope {
    /// Tunnel format version (`"1.0.0"`).
    pub envelope_version: String,
    /// Original source harness prior to routing through hub.
    pub source_harness: HarnessName,
    /// Encoding of `document` or `entry_origins`.
    pub encoding: TunnelEncoding,
    /// Embedded full canonical [`AgentSession`] document (or compressed base64 string).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<TunnelDocumentPayload>,
    /// Compact alternative preserving per-entry origins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_origins: Option<TunnelOriginsPayload>,
    /// Lowercase 64-hex SHA-256 digest of the canonical uncompressed payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checksum_sha256: Option<String>,
    /// RFC 3339 creation timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// Semantic degradation notice emitted when lossless projection is impossible.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DegradationNotice {
    /// Built-in or `X_*` degradation reason code.
    pub code: DegradationCode,
    /// Affected canonical entry identifier if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
    /// Affected stream identifier if applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
    /// Human-readable description of the conversion loss.
    pub message: String,
}

/// Projection mode recorded inside [`FidelityReport`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum FidelityMode {
    /// Source and target harnesses match with byte-exact round-trip fidelity.
    SameHarness,
    /// Source constructs preserved verbatim inside `TunnelEnvelope` via a tunneling hub.
    Tunneled,
    /// Foreign projection with explicit semantic lowering rules applied.
    SemanticLowered,
    /// Multi-harness incremental delta synchronization.
    DeltaSync,
}

/// Summary of conversion fidelity and any semantic degradations encountered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FidelityReport {
    /// Originating harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_harness: Option<HarnessName>,
    /// Target harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_harness: Option<HarnessName>,
    /// True only when full structural and native fidelity was preserved.
    pub lossless: bool,
    /// Conversion or synchronization mode used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<FidelityMode>,
    /// Ordered list of degradation notices emitted during conversion/lowering.
    pub degradations: Vec<DegradationNotice>,
}

/// Root canonical Intermediate Representation (IR) container for a coding agent session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentSession {
    /// Optional `$schema` pointer (`CANONICAL_SESSION_SCHEMA_ID` by default).
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_uri: Option<String>,
    /// Core Agent Session spec version (`"1.0.0"`).
    pub spec_version: String,
    /// Extension declarations active in this document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extensions: Option<ExtensionDeclarationMap>,
    /// Canonical session metadata, origin, workspace, bindings, and sync cursors.
    pub session: SessionMetadata,
    /// Ordered execution streams (at least one).
    pub streams: Vec<ExecutionStream>,
    /// Ordered timeline entries across all streams.
    pub entries: Vec<SessionEntry>,
    /// Preserved auxiliary sidecar artifacts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifacts: Option<Vec<ExternalArtifact>>,
    /// Per-harness auxiliary tables and non-timeline metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_state: Option<HarnessStateMap>,
    /// Conversion/lowering fidelity report.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity_report: Option<FidelityReport>,
}
