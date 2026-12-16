//! Canonical `ContentBlock` variants and tool call/result payloads.

use crate::names::CanonicalToolName;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Declarative tool parameter signature (`ToolSpec`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolSpec {
    /// Native or canonical tool name.
    pub name: String,
    /// Optional human-readable description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Legacy parameter schema map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parameters: Option<Map<String, Value>>,
    /// JSON Schema `input_schema` definition.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<Map<String, Value>>,
    /// Originating MCP server name when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
}

/// Asynchronous subagent status values on [`StructuredToolOutput`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum AsyncToolStatus {
    /// Execution completed synchronously or resolved.
    Completed,
    /// Execution launched asynchronously in background.
    AsyncLaunched,
    /// Execution forked into a sub-context.
    Forked,
}

/// Structured normalized tool execution payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StructuredToolOutput {
    /// Captured standard output text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stdout: Option<String>,
    /// Captured standard error text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr: Option<String>,
    /// Process exit status code when applicable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// Structured diff patch hunks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_patch: Option<Vec<Value>>,
    /// Identifier of a spawned child agent if the tool launched one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spawned_agent_id: Option<String>,
    /// Async execution lifecycle status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub async_status: Option<AsyncToolStatus>,
    /// Paths or structured file descriptors modified by the tool call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files_changed: Option<Vec<Value>>,
    /// Unnormalized provider payload retained verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Value>,
}

/// Either a [`StructuredToolOutput`] object or plain text representation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StructuredOutputValue {
    /// Structured tool output object.
    Structured(StructuredToolOutput),
    /// String output fallback.
    Text(String),
}

/// Tracked file change recorded inside a checkpoint entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointFileChange {
    /// Workspace-relative or absolute file path.
    pub path: String,
    /// Git/file status (`added`, `modified`, `deleted`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Reference into native file-history or backup storage.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_ref: Option<String>,
    /// Pre-change content digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_hash: Option<String>,
    /// Post-change content digest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_hash: Option<String>,
    /// Line additions count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub additions: Option<u64>,
    /// Line deletions count.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deletions: Option<u64>,
}

/// Plain text content unit (`type: "text"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextBlock {
    /// UTF-8 text payload.
    pub text: String,
    /// True if synthetically injected by runtime/harness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthetic: Option<bool>,
    /// True if hidden from prompt construction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored: Option<bool>,
}

/// Reasoning/thinking block (`type: "reasoning"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ReasoningBlock {
    /// Human-readable reasoning text when unredacted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// True when cryptographic or redaction policy hid raw thinking text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redacted: Option<bool>,
    /// Cryptographic reasoning signature (e.g. Anthropic `thinking.signature`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    /// Provider encrypted reasoning payload (e.g. OpenAI encrypted reasoning).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_content: Option<String>,
    /// Additional provider metadata map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<Map<String, Value>>,
    /// Raw thinking wire string if preserved verbatim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_thinking: Option<String>,
}

/// Tool invocation request block (`type: "tool_call"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallBlock {
    /// Correlation call identifier linking to [`ToolResultBlock`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Native tool identifier.
    pub name: String,
    /// Normalized [`CanonicalToolName`] category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_tool: Option<CanonicalToolName>,
    /// Parsed JSON argument object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments: Option<Map<String, Value>>,
    /// Raw unparsed JSON string arguments if non-canonical formatting matters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arguments_raw: Option<String>,
    /// Originating MCP server name if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    /// True if executed provider-side rather than local client runtime.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_executed: Option<bool>,
    /// Additional provider-specific metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<Map<String, Value>>,
}

/// Plain text or ordered nested content blocks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TextOrBlocks {
    /// Plain string representation.
    Text(String),
    /// Nested content blocks.
    Blocks(Vec<ContentBlock>),
}

/// Tool invocation result block (`type: "tool_result"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ToolResultBlock {
    /// Matching [`ToolCallBlock::call_id`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// Tool name echoed on the result record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// True if tool execution reported an error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// Optional status tag (`ok`, `error`, `denied`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Tool output as string or structured content blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<TextOrBlocks>,
    /// Parsed structured output when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structured_output: Option<StructuredOutputValue>,
    /// Elapsed wall duration in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<f64>,
}

/// Encoding mechanism used for [`MediaBlock`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MediaEncoding {
    /// Inline base64-encoded binary data.
    Base64,
    /// URI reference (`https://`, `file://`, `data:`).
    Uri,
    /// Provider-hosted uploaded file ID.
    FileId,
    /// Content omitted during compaction/export.
    Elided,
}

/// Binary media payload or reference (`type: "media"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaBlock {
    /// Coarse media category (`image`, `audio`, `video`, `document`).
    pub media_type: String,
    /// Explicit IANA MIME type when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Payload storage representation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<MediaEncoding>,
    /// Base64 payload bytes when `encoding == Some(MediaEncoding::Base64)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    /// URI when `encoding == Some(MediaEncoding::Uri)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    /// Provider file ID when `encoding == Some(MediaEncoding::FileId)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    /// Placeholder summary when `encoding == Some(MediaEncoding::Elided)`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elided_placeholder: Option<String>,
    /// Optional transcript or alt text for non-text media.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
}

/// Workspace file reference (`type: "file_ref"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FileRefBlock {
    /// Referenced file path.
    pub path: String,
    /// Optional `file://` URI.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uri: Option<String>,
    /// Optional MIME type.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Optional line/column selection range object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range: Option<Map<String, Value>>,
    /// Optional inline snapshot excerpt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// Provider-specific or extension opaque block (`type: "provider_opaque"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderOpaqueBlock {
    /// Originating provider/extension namespace.
    pub provider: String,
    /// Native discriminator string inside `provider`.
    pub native_type: String,
    /// Verbatim JSON payload.
    pub payload: Value,
}

/// Seven canonical content unit variants defined in `agent-session.schema.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContentBlock {
    /// Plain text block.
    Text(TextBlock),
    /// Reasoning/thinking block.
    Reasoning(ReasoningBlock),
    /// Tool invocation request block.
    ToolCall(ToolCallBlock),
    /// Tool execution output block.
    ToolResult(ToolResultBlock),
    /// Image/audio/video/document media block.
    Media(MediaBlock),
    /// Workspace file reference block.
    FileRef(FileRefBlock),
    /// Provider- or extension-specific opaque block.
    ProviderOpaque(ProviderOpaqueBlock),
}
