//! Validated identifiers and reserved namespace types (`HarnessName`, `CanonicalToolName`, `DegradationCode`).

use crate::error::Error;
use regex::Regex;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt;
use std::sync::LazyLock;

static EXT_HARNESS_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^(?:x-[a-z0-9]+(?:-[a-z0-9]+)*|[a-z][a-z0-9-]*(?:\.[a-z0-9-]+)+:[a-z0-9]+(?:-[a-z0-9]+)*)$").ok()
});

static EXT_TOOL_RE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    Regex::new(r"^(?:x-[a-z0-9]+(?:-[a-z0-9]+)*|[a-z][a-z0-9-]*(?:\.[a-z0-9-]+)+:[a-z0-9]+(?:-[a-z0-9]+)*):[a-z0-9]+(?:_[a-z0-9]+)*$").ok()
});

static EXT_DEGRADATION_RE: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"^X_[A-Z0-9]+(?:_[A-Z0-9]+)*$").ok());

/// Returns `true` if `value` matches the reserved extension harness ID pattern
/// (`x-<slug>` or reverse-DNS `<domain>:<slug>`).
#[must_use]
pub fn is_valid_extension_harness_name(value: &str) -> bool {
    EXT_HARNESS_RE.as_ref().is_some_and(|re| re.is_match(value))
}

/// Returns `true` if `value` matches the reserved extension tool pattern
/// (`<extension_harness>:<snake_case_tool>`).
#[must_use]
pub fn is_valid_extension_tool_name(value: &str) -> bool {
    EXT_TOOL_RE.as_ref().is_some_and(|re| re.is_match(value))
}

/// Returns `true` if `value` matches the reserved extension degradation code pattern (`X_*`).
#[must_use]
pub fn is_valid_extension_degradation_code(value: &str) -> bool {
    EXT_DEGRADATION_RE
        .as_ref()
        .is_some_and(|re| re.is_match(value))
}

/// Built-in Agent Session harness identifiers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[non_exhaustive]
pub enum BuiltinHarness {
    /// OpenAI Codex CLI/Desktop/Cloud rollouts.
    #[serde(rename = "codex")]
    Codex,
    /// Anthropic Claude Code / Claude Desktop local sessions.
    #[serde(rename = "claude-code")]
    ClaudeCode,
    /// Google Antigravity (`agy`) trajectories.
    #[serde(rename = "agy")]
    Agy,
    /// Pi coding agent JSONL multi-root trees.
    #[serde(rename = "pi")]
    Pi,
    /// T3 Code CQRS event-sourced orchestration database.
    #[serde(rename = "t3code")]
    T3Code,
    /// Strix security coordinator SQLite/JSON runtime.
    #[serde(rename = "strix")]
    Strix,
    /// Kilo CLI/Desktop V1+V2 relational DB + Git snapshots.
    #[serde(rename = "kilo")]
    Kilo,
    /// Built-in fallback marker `"custom"`.
    #[serde(rename = "custom")]
    Custom,
}

impl BuiltinHarness {
    /// Canonical lowercase identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::ClaudeCode => "claude-code",
            Self::Agy => "agy",
            Self::Pi => "pi",
            Self::T3Code => "t3code",
            Self::Strix => "strix",
            Self::Kilo => "kilo",
            Self::Custom => "custom",
        }
    }

    /// Parses a built-in harness string.
    #[must_use]
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "codex" => Some(Self::Codex),
            "claude-code" => Some(Self::ClaudeCode),
            "agy" => Some(Self::Agy),
            "pi" => Some(Self::Pi),
            "t3code" => Some(Self::T3Code),
            "strix" => Some(Self::Strix),
            "kilo" => Some(Self::Kilo),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }

    /// Whether this harness natively supports tunneling via non-LLM-visible envelopes.
    #[must_use]
    pub const fn supports_tunneling(self) -> bool {
        matches!(self, Self::Pi | Self::Kilo | Self::T3Code)
    }
}

/// Validated extension harness identifier (`x-<slug>` or `<domain>:<slug>`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ExtensionHarnessName(String);

impl ExtensionHarnessName {
    /// Parses and validates an extension harness ID.
    pub fn parse(value: impl Into<String>) -> Result<Self, Error> {
        let s = value.into();
        if !is_valid_extension_harness_name(&s) {
            return Err(Error::validation(
                "INVALID_EXTENSION_HARNESS_NAME",
                format!(
                    "extension harness ID '{s}' must match 'x-<slug>' or reverse-DNS '<domain>:<slug>'"
                ),
            ));
        }
        Ok(Self(s))
    }

    /// Returns the string slice of this extension harness identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ExtensionHarnessName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for ExtensionHarnessName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ExtensionHarnessName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(s).map_err(serde::de::Error::custom)
    }
}

/// Harness identifier union covering the 8 built-in variants and valid namespaced extensions.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum HarnessName {
    /// One of the built-in harness identifiers.
    Builtin(BuiltinHarness),
    /// A namespaced extension harness identifier (`x-*` or `<domain>:<slug>`).
    Extension(ExtensionHarnessName),
}

impl HarnessName {
    /// Parses either a built-in harness ID or a namespaced extension harness ID.
    pub fn parse(value: impl Into<String>) -> Result<Self, Error> {
        let s = value.into();
        if let Some(builtin) = BuiltinHarness::from_str_opt(&s) {
            return Ok(Self::Builtin(builtin));
        }
        ExtensionHarnessName::parse(s).map(Self::Extension)
    }

    /// Returns the string identifier.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Builtin(b) => b.as_str(),
            Self::Extension(ext) => ext.as_str(),
        }
    }
}

impl fmt::Display for HarnessName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for HarnessName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for HarnessName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(s).map_err(serde::de::Error::custom)
    }
}

/// Built-in canonical tool names defined in `agent-session.schema.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BuiltinCanonicalTool {
    /// Read file contents.
    ReadFile,
    /// Write or create a file.
    WriteFile,
    /// Apply an in-place edit or patch to a file.
    EditFile,
    /// Delete a file.
    DeleteFile,
    /// Execute a shell or command line process.
    Shell,
    /// Search file text or regular expressions.
    Grep,
    /// Match file paths by glob pattern.
    Glob,
    /// List directory contents.
    ListDir,
    /// Search the web.
    WebSearch,
    /// Fetch content from a URL.
    WebFetch,
    /// Spawn a subagent or delegate task.
    SpawnAgent,
    /// Request interactive user confirmation or input.
    AskUser,
    /// Invoke an MCP tool.
    Mcp,
    /// Generic fallback canonical tool category.
    Custom,
}

impl BuiltinCanonicalTool {
    /// Returns the snake_case string name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ReadFile => "read_file",
            Self::WriteFile => "write_file",
            Self::EditFile => "edit_file",
            Self::DeleteFile => "delete_file",
            Self::Shell => "shell",
            Self::Grep => "grep",
            Self::Glob => "glob",
            Self::ListDir => "list_dir",
            Self::WebSearch => "web_search",
            Self::WebFetch => "web_fetch",
            Self::SpawnAgent => "spawn_agent",
            Self::AskUser => "ask_user",
            Self::Mcp => "mcp",
            Self::Custom => "custom",
        }
    }

    /// Parses a built-in canonical tool name.
    #[must_use]
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "read_file" => Some(Self::ReadFile),
            "write_file" => Some(Self::WriteFile),
            "edit_file" => Some(Self::EditFile),
            "delete_file" => Some(Self::DeleteFile),
            "shell" => Some(Self::Shell),
            "grep" => Some(Self::Grep),
            "glob" => Some(Self::Glob),
            "list_dir" => Some(Self::ListDir),
            "web_search" => Some(Self::WebSearch),
            "web_fetch" => Some(Self::WebFetch),
            "spawn_agent" => Some(Self::SpawnAgent),
            "ask_user" => Some(Self::AskUser),
            "mcp" => Some(Self::Mcp),
            "custom" => Some(Self::Custom),
            _ => None,
        }
    }
}

/// Canonical tool name covering built-in categories and namespaced extension tools.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum CanonicalToolName {
    /// One of the 14 built-in canonical tool categories.
    Builtin(BuiltinCanonicalTool),
    /// A namespaced extension tool `<ext_harness>:<snake_case_tool>`.
    Extension(String),
}

impl CanonicalToolName {
    /// Parses and validates a [`CanonicalToolName`].
    pub fn parse(value: impl Into<String>) -> Result<Self, Error> {
        let s = value.into();
        if let Some(builtin) = BuiltinCanonicalTool::from_str_opt(&s) {
            return Ok(Self::Builtin(builtin));
        }
        if !is_valid_extension_tool_name(&s) {
            return Err(Error::validation(
                "INVALID_CANONICAL_TOOL_NAME",
                format!(
                    "canonical tool '{s}' must be a built-in tool or match '<extension_harness>:<snake_case_tool>'"
                ),
            ));
        }
        Ok(Self::Extension(s))
    }

    /// Returns the string representation.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Builtin(b) => b.as_str(),
            Self::Extension(ext) => ext,
        }
    }
}

impl fmt::Display for CanonicalToolName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for CanonicalToolName {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for CanonicalToolName {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(s).map_err(serde::de::Error::custom)
    }
}

/// Built-in degradation reason codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[allow(non_camel_case_types)]
#[non_exhaustive]
pub enum BuiltinDegradationCode {
    /// Foreign cryptographic thinking signatures or encrypted tokens were stripped.
    #[serde(rename = "STRIPPED_CRYPTO_REASONING")]
    StrippedCryptoReasoning,
    /// Target-absent tool call/result was folded into plain context blocks.
    #[serde(rename = "FOLDED_FOREIGN_TOOL")]
    FoldedForeignTool,
    /// Inactive non-leaf branches were omitted when targeting a linear harness.
    #[serde(rename = "FLATTENED_INACTIVE_BRANCH")]
    FlattenedInactiveBranch,
    /// Non-destructive `context_edit` overlay metadata could not be natively preserved.
    #[serde(rename = "DROPPED_CONTEXT_EDIT")]
    DroppedContextEdit,
    /// In-place destructive compaction destroyed historical turns prior to capture.
    #[serde(rename = "TRUNCATED_DESTRUCTIVE_COMPACTION")]
    TruncatedDestructiveCompaction,
    /// Sidecar artifacts were omitted during projection.
    #[serde(rename = "OMITTED_SIDECAR_ARTIFACT")]
    OmittedSidecarArtifact,
    /// Fine-grained permission grants were approximated by the target harness.
    #[serde(rename = "DOWNGRADED_PERMISSION_GRANT")]
    DowngradedPermissionGrant,
    /// Compaction boundary links or token counts were approximated.
    #[serde(rename = "APPROXIMATED_COMPACTION_BOUNDARY")]
    ApproximatedCompactionBoundary,
    /// Ambiguous AGY mirror tool call ID link inferred sequentially.
    #[serde(rename = "LOST_TOOL_CALL_ID_LINK")]
    LostToolCallIdLink,
    /// Custom extension entry without native target equivalent.
    #[serde(rename = "UNMAPPED_CUSTOM_ENTRY")]
    UnmappedCustomEntry,
    /// Protobuf payload decoded best-effort without exact raw descriptor match.
    #[serde(rename = "PROTOBUF_BEST_EFFORT_DECODE")]
    ProtobufBestEffortDecode,
    /// Catch-all built-in degradation code.
    #[serde(rename = "OTHER")]
    Other,
}

impl BuiltinDegradationCode {
    /// Returns the uppercase identifier string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StrippedCryptoReasoning => "STRIPPED_CRYPTO_REASONING",
            Self::FoldedForeignTool => "FOLDED_FOREIGN_TOOL",
            Self::FlattenedInactiveBranch => "FLATTENED_INACTIVE_BRANCH",
            Self::DroppedContextEdit => "DROPPED_CONTEXT_EDIT",
            Self::TruncatedDestructiveCompaction => "TRUNCATED_DESTRUCTIVE_COMPACTION",
            Self::OmittedSidecarArtifact => "OMITTED_SIDECAR_ARTIFACT",
            Self::DowngradedPermissionGrant => "DOWNGRADED_PERMISSION_GRANT",
            Self::ApproximatedCompactionBoundary => "APPROXIMATED_COMPACTION_BOUNDARY",
            Self::LostToolCallIdLink => "LOST_TOOL_CALL_ID_LINK",
            Self::UnmappedCustomEntry => "UNMAPPED_CUSTOM_ENTRY",
            Self::ProtobufBestEffortDecode => "PROTOBUF_BEST_EFFORT_DECODE",
            Self::Other => "OTHER",
        }
    }

    /// Parses a built-in degradation code string.
    #[must_use]
    pub fn from_str_opt(s: &str) -> Option<Self> {
        match s {
            "STRIPPED_CRYPTO_REASONING" => Some(Self::StrippedCryptoReasoning),
            "FOLDED_FOREIGN_TOOL" => Some(Self::FoldedForeignTool),
            "FLATTENED_INACTIVE_BRANCH" => Some(Self::FlattenedInactiveBranch),
            "DROPPED_CONTEXT_EDIT" => Some(Self::DroppedContextEdit),
            "TRUNCATED_DESTRUCTIVE_COMPACTION" => Some(Self::TruncatedDestructiveCompaction),
            "OMITTED_SIDECAR_ARTIFACT" => Some(Self::OmittedSidecarArtifact),
            "DOWNGRADED_PERMISSION_GRANT" => Some(Self::DowngradedPermissionGrant),
            "APPROXIMATED_COMPACTION_BOUNDARY" => Some(Self::ApproximatedCompactionBoundary),
            "LOST_TOOL_CALL_ID_LINK" => Some(Self::LostToolCallIdLink),
            "UNMAPPED_CUSTOM_ENTRY" => Some(Self::UnmappedCustomEntry),
            "PROTOBUF_BEST_EFFORT_DECODE" => Some(Self::ProtobufBestEffortDecode),
            "OTHER" => Some(Self::Other),
            _ => None,
        }
    }
}

/// Degradation code covering built-in codes and `X_*` extension codes.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum DegradationCode {
    /// One of the 12 built-in degradation reason codes.
    Builtin(BuiltinDegradationCode),
    /// An extension-defined degradation code matching `^X_[A-Z0-9]+(?:_[A-Z0-9]+)*$`.
    Extension(String),
}

impl DegradationCode {
    /// Parses and validates a [`DegradationCode`].
    pub fn parse(value: impl Into<String>) -> Result<Self, Error> {
        let s = value.into();
        if let Some(builtin) = BuiltinDegradationCode::from_str_opt(&s) {
            return Ok(Self::Builtin(builtin));
        }
        if !is_valid_extension_degradation_code(&s) {
            return Err(Error::validation(
                "INVALID_DEGRADATION_CODE",
                format!(
                    "degradation code '{s}' must be built-in or match '^X_[A-Z0-9]+(?:_[A-Z0-9]+)*$'"
                ),
            ));
        }
        Ok(Self::Extension(s))
    }

    /// Returns the string code.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Builtin(b) => b.as_str(),
            Self::Extension(ext) => ext,
        }
    }
}

impl fmt::Display for DegradationCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl Serialize for DegradationCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for DegradationCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        Self::parse(s).map_err(serde::de::Error::custom)
    }
}
