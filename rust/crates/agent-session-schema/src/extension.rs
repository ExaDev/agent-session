//! Extension declarations and `HarnessExtensionManifest` schemas.

use crate::names::{CanonicalToolName, ExtensionHarnessName};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Document-level declaration for one active extension (`extensions[<id>]`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionDeclaration {
    /// Semantic version of the declared extension.
    pub version: String,
    /// Optional URI of the composed schema or fragment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// Optional URI of the companion [`HarnessExtensionManifest`] JSON file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<String>,
    /// If `true`, unaware tools MUST refuse rather than silently dropping extension state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required: Option<bool>,
    /// Optional human-readable extension description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Extension configuration map (including optional `sha256` digest pins).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<Map<String, Value>>,
}

/// Map of extension harness identifiers to [`ExtensionDeclaration`].
pub type ExtensionDeclarationMap = BTreeMap<ExtensionHarnessName, ExtensionDeclaration>;

/// Native persistence category declared by an extension manifest.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ExtensionStorageKind {
    /// Append-only JSON Lines log.
    Jsonl,
    /// Single JSON document.
    Json,
    /// Embedded SQLite relational database.
    Sqlite,
    /// Protobuf binary store.
    Protobuf,
    /// Multi-file or sidecar layout.
    MultiFile,
    /// Uncategorized storage engine.
    Custom,
}

/// Discovery hints for locating an extension harness's native session stores.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionStorageHint {
    /// Storage backend category.
    pub kind: ExtensionStorageKind,
    /// Candidate filesystem discovery path globs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_paths: Option<Vec<String>>,
    /// Relevant native file extensions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_extensions: Option<Vec<String>>,
}

/// History graph topology supported by an extension harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ExtensionTopology {
    /// Linear turn sequence.
    Linear,
    /// Multi-root branching tree.
    Tree,
    /// Directed acyclic graph with cross-links.
    Dag,
    /// Orchestration graph spanning worker streams.
    OrchestrationGraph,
}

/// Capability advertisement block inside [`HarnessExtensionManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionCapabilities {
    /// Session history topology.
    pub topology: ExtensionTopology,
    /// True if subagent execution streams are supported.
    pub supports_subagents: bool,
    /// True if harness can embed non-LLM-visible tunnel envelopes.
    pub supports_tunneling: bool,
    /// Mechanism name when `supports_tunneling` is `true`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_mechanism: Option<String>,
    /// True if incremental EOF tailing works safely without full re-reads.
    pub supports_append_only_tail: bool,
    /// True if compaction can rewrite history in-place destructively.
    pub destructive_compaction: bool,
    /// Optional flag indicating workspace checkpoint tracking.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_checkpoints: Option<bool>,
    /// Optional flag indicating structured reasoning blocks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_reasoning_blocks: Option<bool>,
}

/// Embedded Draft 2020-12 sub-schemas carried inside a manifest for two-pass validation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ExtensionSchemas {
    /// Optional URI to composed session schema overriding `$dynamicAnchor`s.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composed_session_schema_uri: Option<String>,
    /// Optional URI to composed stream schema overriding `#extStreamHarnessState`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub composed_stream_schema_uri: Option<String>,
    /// Sub-schema validating `harness_state.<harness_id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_state: Option<Value>,
    /// Map of `custom_type` -> sub-schema validating `CustomEntry.data`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_entries: Option<BTreeMap<String, Value>>,
    /// Map of `native_type` -> sub-schema validating `ProviderOpaqueBlock.payload`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque_blocks: Option<BTreeMap<String, Value>>,
}

/// One string or multiple alias strings on `canonical_to_native`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StringOrVec {
    /// Single native tool identifier.
    Single(String),
    /// Priority-ordered native aliases.
    Many(Vec<String>),
}

/// Bidirectional tool-name mapping table declared by an extension.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ExtensionToolMapping {
    /// Map of canonical tool name (built-in or namespaced) -> native tool name(s).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_to_native: Option<BTreeMap<String, StringOrVec>>,
    /// Map of native tool identifier -> canonical tool name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_to_canonical: Option<BTreeMap<String, CanonicalToolName>>,
}

/// Default fidelity severity assigned to an extension degradation code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DegradationSeverity {
    /// Informational annotation only.
    Info,
    /// Minor fidelity difference.
    Warning,
    /// Lossy projection requiring notice.
    Lossy,
}

/// Extension-defined degradation code descriptor (`X_*`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionDegradationDefinition {
    /// Namespaced uppercase degradation code (`X_*`).
    pub code: String,
    /// Explanation of the semantic loss.
    pub description: String,
    /// Optional default severity hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_severity: Option<DegradationSeverity>,
}

/// Declarative mapping runtime engine identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeclarativeMappingEngine {
    /// Reversible JSON crosswalk (`ExaDev/crossmap`).
    Crossmap,
    /// JSONata query/transform expression.
    Jsonata,
    /// `jq` filter expression.
    Jq,
    /// Custom named engine.
    Custom,
}

/// Supported execution direction for a declarative mapping rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeclarativeMappingDirection {
    /// Reversible import and export.
    Bidirectional,
    /// Native -> canonical IR import only.
    Import,
    /// Canonical IR -> native export only.
    Export,
}

/// Granularity target scope of a declarative mapping spec.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DeclarativeMappingScope {
    /// Whole session envelope.
    Session,
    /// Individual timeline entry records.
    Entry,
    /// Auxiliary `harness_state` map.
    HarnessState,
    /// Tool call/result invocation records.
    ToolCall,
}

/// Declarative crosswalk or expression specification bound to a manifest.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ExtensionDeclarativeMapping {
    /// Declarative mapping engine.
    pub engine: DeclarativeMappingEngine,
    /// Transformation directionality.
    pub direction: DeclarativeMappingDirection,
    /// Target IR record scope.
    pub scope: DeclarativeMappingScope,
    /// Optional offline-staged URI for the mapping document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_uri: Option<String>,
    /// Optional inline crosswalk/mapping specification object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_inline: Option<Map<String, Value>>,
    /// Optional notes for runtime operators.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

/// Standalone manifest schema (`agent-session-extension.schema.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HarnessExtensionManifest {
    /// Optional JSON Schema URI.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema_uri: Option<String>,
    /// Extension manifest format version (`"1.0.0"`).
    pub manifest_version: String,
    /// Target Agent Session IR spec version (`"1.0.0"`).
    pub spec_version: String,
    /// Namespaced extension harness identifier (`x-*` or `<domain>:<slug>`).
    pub harness_id: ExtensionHarnessName,
    /// Semantic version of this extension release.
    pub version: String,
    /// Human-readable harness name.
    pub display_name: String,
    /// Optional summary of the extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Optional homepage URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub homepage: Option<String>,
    /// Storage discovery hints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub storage: Option<ExtensionStorageHint>,
    /// Capability advertisement.
    pub capabilities: ExtensionCapabilities,
    /// Embedded sub-schemas and composed schema URIs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schemas: Option<ExtensionSchemas>,
    /// Tool alias table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_aliases: Option<ExtensionToolMapping>,
    /// Custom `X_*` degradation definitions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub degradation_codes: Option<Vec<ExtensionDegradationDefinition>>,
    /// Optional declarative mapping specs (`ExaDev/crossmap`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub declarative_mappings: Option<Vec<ExtensionDeclarativeMapping>>,
}
