//! Canonical `EntryBase`, `EntryOrigin`, and the 16 `SessionEntry` variants.

use crate::block::{
    CheckpointFileChange, ContentBlock, StructuredOutputValue, TextOrBlocks, ToolSpec,
};
use crate::names::{CanonicalToolName, HarnessName};
use crate::types::{ModelRef, TokenUsage, TunnelEnvelope};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Native record provenance preserved for lossless $H \to \text{IR} \to H$ round-trips.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryOrigin {
    /// Native harness that emitted this record.
    pub harness: HarnessName,
    /// Native entry UUID/row ID (`null` when synthetic or unkeyed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_id: Option<String>,
    /// Native type/discriminator tag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_type: Option<String>,
    /// Native stream/subagent/channel ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_stream_id: Option<String>,
    /// Native ordinal or row sequence number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_seq: Option<i64>,
    /// Verbatim JSON native record preserved for byte-exact replay.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
    /// Base64 raw Protobuf wire bytes preserving omitted scalar defaults (`agy`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_protobuf_b64: Option<String>,
    /// Additional unmapped sibling fields captured cleanly (`extra_fields`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extra_fields: Option<Map<String, Value>>,
}

/// Shared envelope fields composed into all 16 [`SessionEntry`] variants (`EntryBase`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EntryBase {
    /// Unique canonical entry identifier within the document.
    pub id: String,
    /// Identifier of the owning [`ExecutionStream`](crate::types::ExecutionStream).
    pub stream_id: String,
    /// 0-based monotonic sequence index within the document or stream.
    pub seq: u64,
    /// Tree/DAG parent entry ID (`None` for root entries).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<String>,
    /// Logical pre-compaction parent ID (`claude-code` `logicalParentUuid`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_parent_id: Option<String>,
    /// RFC 3339 creation timestamp.
    pub timestamp: String,
    /// Optional RFC 3339 completion timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    /// Native provenance container.
    pub origin: EntryOrigin,
    /// Non-semantic tags/flags (such as `codex_ui_mirror: true`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotations: Option<Map<String, Value>>,
}

/// Mode of a [`SystemContextEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum SystemContextMode {
    /// Full system prompt snapshot.
    Full,
    /// Incremental diff against prior system context.
    Delta,
    /// Baseline snapshot at start of a context epoch.
    EpochBaseline,
}

/// System prompt/section/tool declaration entry (`kind: "system_context"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemContextEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Snapshot vs incremental mode.
    pub mode: SystemContextMode,
    /// Full or summarized prompt text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Structured system sections map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sections: Option<Map<String, Value>>,
    /// Tools registered or added at this boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_added: Option<Vec<ToolSpec>>,
    /// Names of tools removed at this boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools_removed: Option<Vec<String>>,
    /// Deferred/lazy tools announced at this boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred_tools: Option<Vec<ToolSpec>>,
    /// Context epoch sequence index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch_seq: Option<u64>,
}

/// Source channel of a [`UserMessageEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UserMessageSource {
    /// Interactive human user turn.
    Human,
    /// Programmatic SDK injection.
    Sdk,
    /// Meta prompt wrapper injected by runtime.
    MetaInjection,
    /// Queued user turn.
    Queued,
    /// Mid-run steer input.
    Steered,
    /// System/background notification delivered as user turn.
    Notification,
    /// Implicit harness turn.
    Implicit,
}

/// Delivery timing for [`UserMessageEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum UserMessageDelivery {
    /// Processed immediately.
    Immediate,
    /// Interrupting steer input.
    Steer,
    /// Queued after active turn.
    Queue,
}

/// User prompt or notification turn (`kind: "user_message"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UserMessageEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Ordered content blocks comprising the prompt.
    pub content: Vec<ContentBlock>,
    /// Originating prompt source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<UserMessageSource>,
    /// Delivery channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery: Option<UserMessageDelivery>,
    /// Native prompt identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_id: Option<String>,
    /// Optional structured XML envelope metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub xml_envelope: Option<Map<String, Value>>,
    /// Native attachment descriptors.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<Map<String, Value>>>,
}

/// Object or string error/snapshot payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ErrorOrString {
    /// Structured JSON map payload.
    Object(Map<String, Value>),
    /// Plain string error/reference.
    Text(String),
}

/// Assistant turn containing text, reasoning, tool calls, etc. (`kind: "assistant_message"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssistantMessageEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Ordered content blocks produced by the assistant.
    pub content: Vec<ContentBlock>,
    /// Upstream provider message ID used for streaming deduplication (`claude-code`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    /// Model reference used for this response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Reasoning effort level active during generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Stop/finish reason string (`end_turn`, `tool_use`, `max_tokens`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_reason: Option<String>,
    /// Token usage metrics attributed to this response.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// True if generated synthetically rather than by an upstream LLM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<bool>,
    /// Error object or message when assistant generation failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorOrString>,
    /// Native snapshot reference metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_ref: Option<ErrorOrString>,
}

/// Lifecycle state of a standalone [`ToolExecutionEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ToolExecutionStatus {
    /// Pending execution.
    Pending,
    /// Currently running.
    Running,
    /// Completed successfully or with output.
    Completed,
    /// Failed with execution error.
    Error,
    /// Cancelled before finishing.
    Canceled,
    /// Rejected by user or permission policy.
    Rejected,
}

/// Dedicated tool call + execution outcome record (`kind: "tool_execution"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolExecutionEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Correlated call identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Native tool identifier.
    pub tool_name: String,
    /// Normalized canonical tool category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_tool: Option<CanonicalToolName>,
    /// Originating [`AssistantMessageEntry`] identifier when split into separate records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_assistant_entry_id: Option<String>,
    /// Tool lifecycle status.
    pub status: ToolExecutionStatus,
    /// Parsed JSON argument object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Map<String, Value>>,
    /// Raw JSON arguments string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments_raw: Option<String>,
    /// True if execution errored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// Result content blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<ContentBlock>>,
    /// Structured tool output or text fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<StructuredOutputValue>,
    /// Elapsed runtime in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    /// MCP server name when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
}

/// Cause that initiated context compaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CompactionTrigger {
    /// Automated token-budget compaction.
    Auto,
    /// Operator-initiated `/compact`.
    Manual,
    /// Destructive in-place history rewrite detected by epoch divergence (`strix`).
    DestructiveRewrite,
}

/// Context compaction boundary entry (`kind: "compaction"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CompactionEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Compaction cause.
    pub trigger: CompactionTrigger,
    /// Compaction summary narrative replacing pruned turns.
    pub summary: String,
    /// Recent trailing excerpt preserved verbatim if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recent: Option<String>,
    /// First entry ID retained un-compacted (`pi` `firstKeptEntryId`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_kept_entry_id: Option<String>,
    /// Replacement entries (`codex` `compacted.replacement_history`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_entries: Option<Vec<Value>>,
    /// Pre-compaction token estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_tokens: Option<u64>,
    /// Post-compaction token estimate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_tokens: Option<u64>,
    /// Compaction window identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    /// Compaction window counter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_number: Option<u64>,
    /// Serialized system checkpoint payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_checkpoint: Option<Map<String, Value>>,
    /// Compaction summarization token usage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// Extra compaction details map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
    /// True if produced by a harness extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_extension: Option<bool>,
}

/// Branch summary recorded across tree navigation (`kind: "branch_summary"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BranchSummaryEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Entry ID from which the summarized branch originated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_entry_id: Option<String>,
    /// Branch summary text.
    pub summary: String,
    /// Token usage for generating the summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<TokenUsage>,
    /// Additional summary metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<Map<String, Value>>,
    /// True if produced by an extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_extension: Option<bool>,
}

/// Overlay operation on [`ContextEditEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContextEditOperation {
    /// Hide target entry from active LLM prompt reconstruction.
    Omit,
    /// Replace target entry prompt content non-destructively.
    Replace,
}

/// Non-destructive context edit overlay (`kind: "context_edit"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContextEditEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Canonical entry ID being overridden.
    pub target_entry_id: String,
    /// Edit operation (`omit` or `replace`).
    pub operation: ContextEditOperation,
    /// Replacement content when `operation == ContextEditOperation::Replace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_content: Option<TextOrBlocks>,
}

/// Model or reasoning-effort selection change (`kind: "model_change"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelChangeEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Newly selected model reference.
    pub model: ModelRef,
    /// Previous model reference if known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_model: Option<ModelRef>,
    /// Updated thinking/reasoning effort level.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
    /// Active agent profile name at change time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
}

/// Out-of-band token/cost accounting event (`kind: "usage_event"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageEventEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Usage event discriminator (`turn_usage`, `cache_warm`, `step_finish`, etc.).
    pub usage_kind: String,
    /// Attributed model reference.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    /// Incremental token usage recorded for this event.
    pub usage: TokenUsage,
    /// Optional running cumulative totals (strictly separate from incremental `usage`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cumulative_usage: Option<TokenUsage>,
    /// Optional qualifier note.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Scope level for a [`PermissionEventEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PermissionScope {
    /// Unspecified grant scope.
    Unspecified,
    /// Valid for a single invocation.
    Once,
    /// Valid for the current conversation/session.
    Conversation,
    /// Valid across the current workspace directory.
    Workspace,
    /// Valid across the project configuration.
    Project,
    /// Valid globally across user configuration.
    Global,
}

/// Permission request/grant/denial audit record (`kind: "permission_event"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionEventEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Requested action or tool/mode change description.
    pub action: String,
    /// Target file, command, or domain resource.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// True if `target` refers to a directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_directory: Option<bool>,
    /// `Some(true)` = allow, `Some(false)` = deny, `None` = ask/prompt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<bool>,
    /// Effective grant scope.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<PermissionScope>,
    /// Custom user denial feedback instruction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_deny_instruction: Option<String>,
    /// Human-readable decision summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Matched policy rule expression or detail text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Policy source tag (`policy`, `user`, `harness_mode`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_source: Option<String>,
}

/// Checkpoint persistence mechanism.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum CheckpointKind {
    /// Git tree/commit snapshot.
    GitSnapshot,
    /// Harness-managed file backup directory (`file-history`).
    FileHistory,
    /// Unified diff blob stored inside DB.
    DiffBlob,
    /// Explicit git/workspace revert marker.
    Revert,
    /// Interactive timeline rewind marker.
    Rewind,
}

/// Workspace snapshot, file history backup, diff, or rewind entry (`kind: "checkpoint"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CheckpointEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Checkpoint identifier.
    pub checkpoint_id: String,
    /// Checkpoint scope identifier (`t3code` `checkpoint_scope_id`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    /// Parent checkpoint identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_checkpoint_id: Option<String>,
    /// Mechanism used to store or restore workspace state.
    pub checkpoint_kind: CheckpointKind,
    /// Git commit/tree hash or backup tag.
    #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
    pub git_ref: Option<String>,
    /// Inclusive/starting sequence index for diff range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_seq: Option<u64>,
    /// Ending sequence index for diff range.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_seq: Option<u64>,
    /// Unified diff text payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub diff_text: Option<String>,
    /// Per-file change summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<CheckpointFileChange>>,
    /// Restore outcome (`restored`, `snapshots-disabled`, `unavailable`, `not-a-git-repo`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_restore_status: Option<String>,
}

/// Payload format inside [`PlanEntry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PlanFormat {
    /// Markdown implementation plan narrative.
    Markdown,
    /// Task/todo checklist items.
    Todos,
    /// Arbitrary structured plan JSON steps.
    Structured,
}

/// Implementation plan or todo state entry (`kind: "plan"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlanEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Plan identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan_id: Option<String>,
    /// Plan title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Plan lifecycle status (`draft`, `active`, `completed`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Format classification.
    pub format: PlanFormat,
    /// Markdown or textual plan body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
    /// Structured todo or milestone items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub items: Option<Vec<Map<String, Value>>>,
}

/// Cross-stream or peer mesh communication entry (`kind: "inter_agent_message"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct InterAgentMessageEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Sender stream or peer identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_stream_id: Option<String>,
    /// Recipient stream, room, or peer identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_stream_id: Option<String>,
    /// Delivery priority label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<String>,
    /// Whether receipt triggers an immediate agent turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger_turn: Option<bool>,
    /// Message text payload.
    pub content: String,
    /// Delivery/read acknowledgment flag.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub read: Option<bool>,
}

/// Out-of-band session/entry annotation or bookmark (`kind: "annotation"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnnotationEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Target entry ID when annotating a specific entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_entry_id: Option<String>,
    /// Label or tag text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Summary title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Detailed note body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Leaf entry ID associated with title/session bookmark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leaf_entry_id: Option<String>,
}

/// Runtime system/lifecycle event entry (`kind: "system_event"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemEventEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// System event subtype (`turn_duration`, `hook_response`, `retry`, etc.).
    pub subtype: String,
    /// Severity level (`info`, `warn`, `error`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    /// Human-readable message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Event duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
    /// Optional structured or textual error payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorOrString>,
    /// Arbitrary system event payload map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Map<String, Value>>,
}

/// Typed JSON data or [`TunnelEnvelope`] payload on [`CustomEntry`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum CustomData {
    /// Lossless `agent-session.envelope.v1` container.
    Tunnel(Box<TunnelEnvelope>),
    /// Arbitrary JSON extension payload.
    Json(Value),
}

/// Extension-owned or tunnel envelope entry (`kind: "custom"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CustomEntry {
    /// Shared entry header.
    #[serde(flatten)]
    pub base: EntryBase,
    /// Namespaced extension or tunnel discriminator (e.g. `agent-session.envelope.v1`, `x-hookloom.event.v1`).
    pub custom_type: String,
    /// True if included in LLM prompt context; false for non-LLM persistence & tunneling.
    pub participates_in_context: bool,
    /// Whether interactive UI should render this entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<bool>,
    /// Context content when `participates_in_context == true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<TextOrBlocks>,
    /// Extension data payload or [`TunnelEnvelope`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<CustomData>,
}

/// Discriminated union of all 16 canonical Agent Session entry types.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SessionEntry {
    /// System prompt snapshot or incremental diff.
    SystemContext(SystemContextEntry),
    /// User message turn.
    UserMessage(UserMessageEntry),
    /// Assistant message turn.
    AssistantMessage(AssistantMessageEntry),
    /// Dedicated tool execution lifecycle record.
    ToolExecution(ToolExecutionEntry),
    /// Context compaction summary / epoch boundary.
    Compaction(CompactionEntry),
    /// Branch navigation summary.
    BranchSummary(BranchSummaryEntry),
    /// Non-destructive context edit overlay.
    ContextEdit(ContextEditEntry),
    /// Model or thinking level change.
    ModelChange(ModelChangeEntry),
    /// Out-of-band token/cost accounting event.
    UsageEvent(UsageEventEntry),
    /// Permission request/grant/denial audit record.
    PermissionEvent(PermissionEventEntry),
    /// Workspace snapshot/file backup/diff/revert marker.
    Checkpoint(CheckpointEntry),
    /// Plan/todo list record.
    Plan(PlanEntry),
    /// Cross-stream or inter-agent communication record.
    InterAgentMessage(InterAgentMessageEntry),
    /// Session or entry annotation.
    Annotation(AnnotationEntry),
    /// Harness lifecycle/runtime system event.
    SystemEvent(SystemEventEntry),
    /// Extension custom record or lossless `TunnelEnvelope`.
    Custom(CustomEntry),
}

impl SessionEntry {
    /// Returns a shared reference to the [`EntryBase`] common header.
    #[must_use]
    pub const fn base(&self) -> &EntryBase {
        match self {
            Self::SystemContext(e) => &e.base,
            Self::UserMessage(e) => &e.base,
            Self::AssistantMessage(e) => &e.base,
            Self::ToolExecution(e) => &e.base,
            Self::Compaction(e) => &e.base,
            Self::BranchSummary(e) => &e.base,
            Self::ContextEdit(e) => &e.base,
            Self::ModelChange(e) => &e.base,
            Self::UsageEvent(e) => &e.base,
            Self::PermissionEvent(e) => &e.base,
            Self::Checkpoint(e) => &e.base,
            Self::Plan(e) => &e.base,
            Self::InterAgentMessage(e) => &e.base,
            Self::Annotation(e) => &e.base,
            Self::SystemEvent(e) => &e.base,
            Self::Custom(e) => &e.base,
        }
    }

    /// Returns a mutable reference to the [`EntryBase`] common header.
    pub fn base_mut(&mut self) -> &mut EntryBase {
        match self {
            Self::SystemContext(e) => &mut e.base,
            Self::UserMessage(e) => &mut e.base,
            Self::AssistantMessage(e) => &mut e.base,
            Self::ToolExecution(e) => &mut e.base,
            Self::Compaction(e) => &mut e.base,
            Self::BranchSummary(e) => &mut e.base,
            Self::ContextEdit(e) => &mut e.base,
            Self::ModelChange(e) => &mut e.base,
            Self::UsageEvent(e) => &mut e.base,
            Self::PermissionEvent(e) => &mut e.base,
            Self::Checkpoint(e) => &mut e.base,
            Self::Plan(e) => &mut e.base,
            Self::InterAgentMessage(e) => &mut e.base,
            Self::Annotation(e) => &mut e.base,
            Self::SystemEvent(e) => &mut e.base,
            Self::Custom(e) => &mut e.base,
        }
    }

    /// Returns the canonical `"kind"` discriminator string for this entry.
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::SystemContext(_) => "system_context",
            Self::UserMessage(_) => "user_message",
            Self::AssistantMessage(_) => "assistant_message",
            Self::ToolExecution(_) => "tool_execution",
            Self::Compaction(_) => "compaction",
            Self::BranchSummary(_) => "branch_summary",
            Self::ContextEdit(_) => "context_edit",
            Self::ModelChange(_) => "model_change",
            Self::UsageEvent(_) => "usage_event",
            Self::PermissionEvent(_) => "permission_event",
            Self::Checkpoint(_) => "checkpoint",
            Self::Plan(_) => "plan",
            Self::InterAgentMessage(_) => "inter_agent_message",
            Self::Annotation(_) => "annotation",
            Self::SystemEvent(_) => "system_event",
            Self::Custom(_) => "custom",
        }
    }
}
