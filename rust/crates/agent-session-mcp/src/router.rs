//! Read-only JSON-RPC 2.0 Model Context Protocol (MCP) router for `agent-session`.

use agent_session_adapters::{AdapterContext, AdapterRegistry, DiscoveredSession};
use agent_session_core::{
    HandoffOptions, IncompleteTail, RedactOptions, RedactionPatternBundle, RedactionRule,
    RedactionSummary, Redactor, build_handoff, filter_entries, query_transcript,
    traverse_active_branch,
};
use agent_session_schema::{
    AgentSession, BuiltinHarness, ContentBlock, Error, ExtensionRegistry, HarnessName,
    ResourceLimits, SessionEntry, check_json_limits,
};
use agent_session_store::{
    ENV_AGENT_SHIM_HOME, ENV_AGENT_SHIM_IDENTITY_ID, ENV_CLAUDE_CONFIG_DIR, EnvSnapshot,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt;
use std::path::{Component, Path, PathBuf};

/// MCP protocol version advertised during `initialize`.
pub const MCP_PROTOCOL_VERSION: &str = "2024-11-05";

/// Supported MCP protocol versions negotiated with incoming clients.
const SUPPORTED_PROTOCOL_VERSIONS: &[&str] = &["2024-11-05", "2025-03-26", "2025-06-18"];

/// Static catalog resource URI listing discovered sessions.
pub const RESOURCE_URI_SESSIONS: &str = "agent-session://sessions";

/// Parameterized resource URI template reading one canonical session by ID.
pub const RESOURCE_TEMPLATE_SESSION: &str = "agent-session://sessions/{id}";

/// JSON-RPC parse error code (`-32700`).
pub const JSONRPC_PARSE_ERROR: i64 = -32700;
/// JSON-RPC invalid request code (`-32600`).
pub const JSONRPC_INVALID_REQUEST: i64 = -32600;
/// JSON-RPC method or unknown/mutating tool not found code (`-32601`).
pub const JSONRPC_METHOD_NOT_FOUND: i64 = -32601;
/// JSON-RPC invalid params code (`-32602`).
pub const JSONRPC_INVALID_PARAMS: i64 = -32602;
/// JSON-RPC internal error code (`-32603`).
pub const JSONRPC_INTERNAL_ERROR: i64 = -32603;
/// MCP resource not found code (`-32002`).
pub const MCP_RESOURCE_NOT_FOUND: i64 = -32002;

/// Strictly read-only MCP tool names registered by [`McpRouter`].
pub const READ_ONLY_TOOL_NAMES: &[&str] = &[
    "session_list",
    "session_search",
    "session_read",
    "session_handoff",
];

/// Configuration controlling discovery roots, redaction, and resource bounds for [`McpRouter`].
#[derive(Debug, Clone)]
pub struct McpServerConfig {
    /// Per-harness native storage roots scanned during discovery and path confinement checks.
    pub search_roots: BTreeMap<HarnessName, Vec<PathBuf>>,
    /// Resource bounds guarding request sizes, decompression, and entry scans.
    pub limits: ResourceLimits,
    /// When `true` (default), masks user home prefixes in returned paths and metadata.
    pub redact_home_paths: bool,
    /// Maximum number of discovered files metadata-inspected or scanned per call.
    pub max_discovered_sessions: usize,
    /// Optional custom redaction rules appended on top of built-in secret rules.
    pub extra_redaction_rules: Vec<RedactionRule>,
    /// Optional domain redaction pattern bundles appended on top of built-in rules.
    pub extra_redaction_bundles: Vec<RedactionPatternBundle>,
}

impl Default for McpServerConfig {
    fn default() -> Self {
        Self {
            search_roots: BTreeMap::new(),
            limits: ResourceLimits::default(),
            redact_home_paths: true,
            max_discovered_sessions: 500,
            extra_redaction_rules: Vec::new(),
            extra_redaction_bundles: Vec::new(),
        }
    }
}

impl McpServerConfig {
    /// Creates an [`McpServerConfig`] pre-populated with explicit per-harness search roots.
    #[must_use]
    pub fn with_roots(search_roots: BTreeMap<HarnessName, Vec<PathBuf>>) -> Self {
        Self {
            search_roots,
            ..Self::default()
        }
    }

    /// Derives default OS discovery roots for all 7 built-in harnesses from process environment.
    #[must_use]
    pub fn from_os_env() -> Self {
        let env = EnvSnapshot::capture_os();
        Self::from_env_snapshot(&env)
    }

    /// Derives default discovery roots for all 7 built-in harnesses from an explicit [`EnvSnapshot`].
    #[must_use]
    pub fn from_env_snapshot(env: &EnvSnapshot) -> Self {
        let mut search_roots: BTreeMap<HarnessName, Vec<PathBuf>> = BTreeMap::new();
        let home = env
            .get("HOME")
            .or_else(|| env.get("USERPROFILE"))
            .map(PathBuf::from);

        let mut claude_roots: Vec<PathBuf> = Vec::new();
        if let Some(cfg) = env.get(ENV_CLAUDE_CONFIG_DIR) {
            claude_roots.push(PathBuf::from(cfg));
        }
        if let Some(shim_home) = env.get(ENV_AGENT_SHIM_HOME) {
            if let Some(identity_id) = env.get(ENV_AGENT_SHIM_IDENTITY_ID) {
                claude_roots.push(
                    PathBuf::from(shim_home)
                        .join("identities")
                        .join(identity_id)
                        .join("claude"),
                );
            } else {
                claude_roots.push(PathBuf::from(shim_home).join("identities"));
            }
        }
        if let Some(home_dir) = &home {
            claude_roots.push(home_dir.join(".claude"));
            claude_roots.push(home_dir.join(".claude-use"));

            search_roots.insert(
                HarnessName::Builtin(BuiltinHarness::Codex),
                vec![home_dir.join(".codex").join("sessions")],
            );
            search_roots.insert(
                HarnessName::Builtin(BuiltinHarness::Agy),
                vec![home_dir.join(".gemini").join("antigravity")],
            );
            search_roots.insert(
                HarnessName::Builtin(BuiltinHarness::Pi),
                vec![home_dir.join(".pi").join("agent").join("sessions")],
            );
            search_roots.insert(
                HarnessName::Builtin(BuiltinHarness::T3Code),
                vec![home_dir.join(".t3").join("userdata")],
            );
            search_roots.insert(
                HarnessName::Builtin(BuiltinHarness::Strix),
                vec![home_dir.join(".strix")],
            );
            search_roots.insert(
                HarnessName::Builtin(BuiltinHarness::Kilo),
                vec![
                    home_dir.join(".kilo"),
                    home_dir.join(".local").join("share").join("kilo"),
                ],
            );
        }
        if !claude_roots.is_empty() {
            search_roots.insert(
                HarnessName::Builtin(BuiltinHarness::ClaudeCode),
                claude_roots,
            );
        }

        Self::with_roots(search_roots)
    }

    fn redactor(&self) -> Result<Redactor, Error> {
        let mut redactor = Redactor::with_builtin_rules();
        for rule in &self.extra_redaction_rules {
            redactor.add_rule(rule)?;
        }
        for bundle in &self.extra_redaction_bundles {
            redactor.add_bundle(bundle)?;
        }
        Ok(redactor)
    }

    fn redact_options(&self) -> RedactOptions {
        let mut opts = RedactOptions::default();
        opts.redact_secrets = true;
        opts.redact_home_paths = self.redact_home_paths;
        opts.strip_crypto_reasoning = true;
        opts.strip_raw_origins = true;
        opts
    }
}

/// JSON-RPC 2.0 response payload returned for non-notification requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    /// Fixed JSON-RPC version string `"2.0"`.
    pub jsonrpc: String,
    /// Echoed request identifier (`null` when parse/invalid-request could not read an ID).
    pub id: Value,
    /// Successful result payload when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    /// JSON-RPC error object when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// JSON-RPC 2.0 error body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JsonRpcError {
    /// Standard JSON-RPC or MCP error code.
    pub code: i64,
    /// Human-readable diagnostic message.
    pub message: String,
    /// Optional structured error details (`kind`, `code`, etc.).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl JsonRpcResponse {
    fn ok(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: Some(result),
            error: None,
        }
    }

    fn err(id: Value, code: i64, message: impl Into<String>, data: Option<Value>) -> Self {
        Self {
            jsonrpc: "2.0".to_owned(),
            id,
            result: None,
            error: Some(JsonRpcError {
                code,
                message: message.into(),
                data,
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct DiscoveredSessionSummary {
    session_id: String,
    native_session_id: String,
    harness: HarnessName,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity_id: Option<String>,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at_unix_secs: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    size_bytes: Option<u64>,
    is_compressed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    entry_count: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    incomplete_tail: Option<IncompleteTail>,
    #[serde(skip_serializing_if = "Option::is_none")]
    decode_error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
struct SearchEntryMatch {
    entry_id: String,
    stream_id: String,
    seq: u64,
    kind: String,
    timestamp: String,
    snippet: String,
}

#[derive(Debug, Clone, Serialize)]
struct SearchSessionHit {
    session_id: String,
    native_session_id: String,
    harness: HarnessName,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at_unix_secs: Option<u64>,
    matched_entries: Vec<SearchEntryMatch>,
}

#[derive(Debug, Clone)]
struct LoadedRedactedSession {
    discovered: Option<DiscoveredSession>,
    harness: HarnessName,
    path: PathBuf,
    redacted: AgentSession,
    redaction: RedactionSummary,
    incomplete_tail: Option<IncompleteTail>,
}

/// Strictly read-only, deterministic MCP request router backed by [`AdapterRegistry`] and
/// [`AdapterContext`].
///
/// Mutating operations (`convert`, `sync`, rollback, adapter writes, external network calls) are
/// intentionally absent from both tool discovery (`tools/list`) and dispatch (`tools/call`). Every
/// response passes through [`Redactor`] with secret redaction, cryptographic reasoning stripping,
/// and raw origin stripping enabled.
#[derive(Clone)]
pub struct McpRouter {
    config: McpServerConfig,
    context: AdapterContext,
    adapters: AdapterRegistry,
    extensions: ExtensionRegistry,
}

impl fmt::Debug for McpRouter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpRouter")
            .field("config", &self.config)
            .field("adapters", &self.adapters)
            .field("extensions", &self.extensions)
            .finish_non_exhaustive()
    }
}

impl McpRouter {
    /// Creates a new read-only [`McpRouter`] using explicit config and injected OS/in-memory ports.
    #[must_use]
    pub fn new(config: McpServerConfig, context: AdapterContext) -> Self {
        Self {
            config,
            context,
            adapters: AdapterRegistry::with_builtins(),
            extensions: ExtensionRegistry::new(),
        }
    }

    /// Creates a new read-only [`McpRouter`] reusing pre-populated adapter and extension registries.
    #[must_use]
    pub fn with_registries(
        config: McpServerConfig,
        context: AdapterContext,
        adapters: AdapterRegistry,
        extensions: ExtensionRegistry,
    ) -> Self {
        Self {
            config,
            context,
            adapters,
            extensions,
        }
    }

    /// Creates a new read-only [`McpRouter`] wired to default OS ports and environment roots.
    #[must_use]
    pub fn with_os_default(state_root: impl Into<PathBuf>) -> Self {
        Self::new(
            McpServerConfig::from_os_env(),
            AdapterContext::os_default(state_root),
        )
    }

    /// Returns a shared reference to the router's [`AdapterRegistry`].
    #[must_use]
    pub const fn adapters(&self) -> &AdapterRegistry {
        &self.adapters
    }

    /// Returns a mutable reference to the router's [`AdapterRegistry`] for custom adapter registration.
    pub fn adapters_mut(&mut self) -> &mut AdapterRegistry {
        &mut self.adapters
    }

    /// Returns a shared reference to the router's [`ExtensionRegistry`].
    #[must_use]
    pub const fn extensions(&self) -> &ExtensionRegistry {
        &self.extensions
    }

    /// Returns a mutable reference to the router's [`ExtensionRegistry`].
    pub fn extensions_mut(&mut self) -> &mut ExtensionRegistry {
        &mut self.extensions
    }

    /// Returns a shared reference to [`McpServerConfig`].
    #[must_use]
    pub const fn config(&self) -> &McpServerConfig {
        &self.config
    }

    /// Handles a single newline-delimited JSON-RPC 2.0 request payload string.
    ///
    /// Returns `None` when the message is a valid JSON-RPC notification (no `"id"` field).
    #[must_use]
    pub fn handle_line(&self, line: &str) -> Option<JsonRpcResponse> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.len() > self.config.limits.max_frame_bytes {
            return Some(JsonRpcResponse::err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                format!(
                    "MCP request exceeds max_frame_bytes ({} > {})",
                    trimmed.len(),
                    self.config.limits.max_frame_bytes
                ),
                Some(error_data(&Error::resource_limit(
                    "MCP_FRAME_TOO_LARGE",
                    "incoming MCP JSON-RPC message exceeds configured max_frame_bytes",
                ))),
            ));
        }

        let value: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(err) => {
                return Some(JsonRpcResponse::err(
                    Value::Null,
                    JSONRPC_PARSE_ERROR,
                    format!("invalid JSON-RPC payload: {err}"),
                    None,
                ));
            }
        };

        if let Err(err) = check_json_limits(&value, &self.config.limits) {
            let id = value.get("id").cloned().unwrap_or(Value::Null);
            return Some(JsonRpcResponse::err(
                id,
                JSONRPC_INVALID_REQUEST,
                err.message.clone(),
                Some(error_data(&err)),
            ));
        }

        self.handle_value(&value)
    }

    /// Handles a parsed JSON-RPC 2.0 message [`Value`].
    ///
    /// Returns `None` for notifications (requests omitting `"id"`).
    #[must_use]
    pub fn handle_value(&self, request: &Value) -> Option<JsonRpcResponse> {
        let Some(obj) = request.as_object() else {
            return Some(JsonRpcResponse::err(
                Value::Null,
                JSONRPC_INVALID_REQUEST,
                "JSON-RPC message must be a JSON object",
                None,
            ));
        };

        let id_opt = obj.get("id").cloned();
        let has_id = id_opt.is_some();

        let Some(version) = obj.get("jsonrpc").and_then(Value::as_str) else {
            return Some(JsonRpcResponse::err(
                id_opt.unwrap_or(Value::Null),
                JSONRPC_INVALID_REQUEST,
                "missing or non-string jsonrpc field",
                None,
            ));
        };
        if version != "2.0" {
            return Some(JsonRpcResponse::err(
                id_opt.unwrap_or(Value::Null),
                JSONRPC_INVALID_REQUEST,
                format!("unsupported jsonrpc version '{version}'; expected '2.0'"),
                None,
            ));
        }

        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return Some(JsonRpcResponse::err(
                id_opt.unwrap_or(Value::Null),
                JSONRPC_INVALID_REQUEST,
                "missing or non-string JSON-RPC method",
                None,
            ));
        };

        if !has_id || method.starts_with("notifications/") {
            if !has_id {
                return None;
            }
            return Some(JsonRpcResponse::ok(
                id_opt.unwrap_or(Value::Null),
                json!({}),
            ));
        }

        let id = id_opt.unwrap_or(Value::Null);
        let params = obj.get("params");

        let outcome = match method {
            "initialize" => Ok(handle_initialize(params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(handle_tools_list()),
            "tools/call" => self.handle_tools_call(params),
            "resources/list" => Ok(handle_resources_list()),
            "resources/templates/list" => Ok(handle_resource_templates_list()),
            "resources/read" => self.handle_resources_read(params),
            other => Err((
                JSONRPC_METHOD_NOT_FOUND,
                format!("method '{other}' is not supported by read-only agent-session-mcp"),
                None,
            )),
        };

        match outcome {
            Ok(result) => Some(JsonRpcResponse::ok(id, result)),
            Err((code, message, data)) => Some(JsonRpcResponse::err(id, code, message, data)),
        }
    }

    fn handle_tools_call(
        &self,
        params: Option<&Value>,
    ) -> Result<Value, (i64, String, Option<Value>)> {
        let Some(params_obj) = params.and_then(Value::as_object) else {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "tools/call requires an object params payload".to_owned(),
                None,
            ));
        };
        let Some(tool_name) = params_obj.get("name").and_then(Value::as_str) else {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "tools/call params missing string 'name'".to_owned(),
                None,
            ));
        };

        let empty_map = Map::new();
        let args = match params_obj.get("arguments") {
            None | Some(Value::Null) => &empty_map,
            Some(Value::Object(map)) => map,
            Some(_) => {
                return Err((
                    JSONRPC_INVALID_PARAMS,
                    "tools/call 'arguments' must be an object when provided".to_owned(),
                    None,
                ));
            }
        };

        if !READ_ONLY_TOOL_NAMES.contains(&tool_name) {
            return Err((
                JSONRPC_METHOD_NOT_FOUND,
                format!(
                    "tool '{tool_name}' is unavailable: agent-session-mcp exposes only read-only discovery, search, recall, and handoff tools"
                ),
                None,
            ));
        }

        let exec = match tool_name {
            "session_list" => self.tool_session_list(args),
            "session_search" => self.tool_session_search(args),
            "session_read" => self.tool_session_read(args),
            "session_handoff" => self.tool_session_handoff(args),
            _ => unreachable!(),
        };

        match exec {
            Ok(structured) => Ok(tool_success(structured)),
            Err(ToolExecError::InvalidParams(msg)) => Err((JSONRPC_INVALID_PARAMS, msg, None)),
            Err(ToolExecError::Domain(err)) => Ok(tool_error(&err)),
        }
    }

    fn handle_resources_read(
        &self,
        params: Option<&Value>,
    ) -> Result<Value, (i64, String, Option<Value>)> {
        let Some(params_obj) = params.and_then(Value::as_object) else {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "resources/read requires an object params payload".to_owned(),
                None,
            ));
        };
        let Some(uri) = params_obj.get("uri").and_then(Value::as_str) else {
            return Err((
                JSONRPC_INVALID_PARAMS,
                "resources/read requires string 'uri'".to_owned(),
                None,
            ));
        };

        if uri == RESOURCE_URI_SESSIONS {
            let catalog = self
                .build_session_catalog(
                    None,
                    None,
                    None,
                    None,
                    self.config.max_discovered_sessions,
                    true,
                )
                .map_err(|err| {
                    (
                        JSONRPC_INTERNAL_ERROR,
                        err.message.clone(),
                        Some(error_data(&err)),
                    )
                })?;
            let text = serde_json::to_string_pretty(&catalog).map_err(|err| {
                (
                    JSONRPC_INTERNAL_ERROR,
                    format!("failed to serialize session catalog: {err}"),
                    None,
                )
            })?;
            return Ok(json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": "application/json",
                    "text": text,
                }]
            }));
        }

        let Some(raw_id) = uri.strip_prefix("agent-session://sessions/") else {
            return Err((
                JSONRPC_INVALID_PARAMS,
                format!(
                    "unsupported resource URI '{uri}'; expected '{RESOURCE_URI_SESSIONS}' or '{RESOURCE_TEMPLATE_SESSION}'"
                ),
                None,
            ));
        };
        if raw_id.is_empty() || raw_id.contains('/') {
            return Err((
                JSONRPC_INVALID_PARAMS,
                format!("invalid session resource URI '{uri}'"),
                None,
            ));
        }

        let decoded_id = percent_decode(raw_id);
        let loaded = self.load_session_by_id(&decoded_id).map_err(|err| {
            let code = if err.code == "SESSION_NOT_FOUND" {
                MCP_RESOURCE_NOT_FOUND
            } else {
                match err.kind {
                    agent_session_schema::ErrorKind::ValidationError => JSONRPC_INVALID_PARAMS,
                    _ => JSONRPC_INTERNAL_ERROR,
                }
            };
            (code, err.message.clone(), Some(error_data(&err)))
        })?;

        let text = serde_json::to_string_pretty(&loaded.redacted).map_err(|err| {
            (
                JSONRPC_INTERNAL_ERROR,
                format!("failed to serialize redacted session: {err}"),
                None,
            )
        })?;

        Ok(json!({
            "contents": [{
                "uri": uri,
                "mimeType": "application/json",
                "text": text,
            }]
        }))
    }

    fn tool_session_list(&self, args: &Map<String, Value>) -> Result<Value, ToolExecError> {
        let harness = parse_optional_harness(args, "harness")?;
        let identity_id = parse_optional_string_alias(args, "identity", "identity_id")?;
        let cwd_filter = parse_optional_string(args, "cwd")?;
        let since_unix_secs = parse_optional_since(args, "since")?;
        let limit = parse_optional_usize(args, "limit", 50, 1, 500)?;
        let include_metadata = parse_optional_bool(args, "include_metadata", true)?;

        let catalog = self
            .build_session_catalog(
                harness,
                identity_id.as_deref(),
                cwd_filter.as_deref(),
                since_unix_secs,
                limit,
                include_metadata,
            )
            .map_err(ToolExecError::Domain)?;

        Ok(json!({
            "count": catalog.len(),
            "sessions": catalog,
        }))
    }

    fn tool_session_search(&self, args: &Map<String, Value>) -> Result<Value, ToolExecError> {
        let query = parse_optional_string(args, "query")?;
        let harnesses = parse_optional_harness_list(args, "harnesses", "harness")?;
        let identity_id = parse_optional_string_alias(args, "identity", "identity_id")?;
        let kinds = parse_optional_string_list(args, "kinds", "entry_kind")?;
        let filter_val = args
            .get("predicate")
            .filter(|v| !v.is_null())
            .cloned()
            .or_else(|| args.get("filter").filter(|v| !v.is_null()).cloned());
        let limit = parse_optional_usize(args, "limit", 20, 1, 200)?;

        if query.is_none() && kinds.is_empty() && filter_val.is_none() {
            return Err(ToolExecError::InvalidParams(
                "session_search requires at least one of 'query', 'kinds'/'entry_kind', or 'predicate'/'filter'"
                    .to_owned(),
            ));
        }

        let redactor = self.config.redactor().map_err(ToolExecError::Domain)?;
        let redact_opts = self.config.redact_options();
        let discovered = self
            .discover_filtered_multi(&harnesses, identity_id.as_deref())
            .map_err(ToolExecError::Domain)?;

        let query_lower = query.as_deref().map(str::to_lowercase);
        let mut hits: Vec<SearchSessionHit> = Vec::new();
        let mut scanned: usize = 0;

        for item in discovered
            .into_iter()
            .take(self.config.max_discovered_sessions)
        {
            if hits.len() >= limit {
                break;
            }
            scanned = scanned.saturating_add(1);
            let Ok(decoded) = self.adapters.read(&item.harness, &item.path, &self.context) else {
                continue;
            };
            let Ok((redacted, _)) = redactor.redact_session(&decoded.session, &redact_opts) else {
                continue;
            };

            let candidate_entries: Vec<SessionEntry> = if let Some(filter) = &filter_val {
                filter_entries(&redacted.entries, filter).map_err(ToolExecError::Domain)?
            } else {
                redacted.entries.clone()
            };

            let mut matched_entries: Vec<SearchEntryMatch> = Vec::new();
            for entry in &candidate_entries {
                if !kinds.is_empty() && !kinds.iter().any(|k| k == entry.kind()) {
                    continue;
                }
                let text = entry_search_text(entry);
                if let Some(q) = &query_lower {
                    let hay_title = redacted
                        .session
                        .title
                        .as_deref()
                        .map(str::to_lowercase)
                        .unwrap_or_default();
                    let hay_text = text.to_lowercase();
                    if !hay_text.contains(q) && !hay_title.contains(q) {
                        continue;
                    }
                }
                matched_entries.push(SearchEntryMatch {
                    entry_id: entry.base().id.clone(),
                    stream_id: entry.base().stream_id.clone(),
                    seq: entry.base().seq,
                    kind: entry.kind().to_owned(),
                    timestamp: entry.base().timestamp.clone(),
                    snippet: truncate_chars(&text, 240),
                });
                if matched_entries.len() >= 10 {
                    break;
                }
            }

            let title_only_match =
                if matched_entries.is_empty() && kinds.is_empty() && filter_val.is_none() {
                    query_lower.as_ref().is_some_and(|q| {
                        redacted
                            .session
                            .title
                            .as_deref()
                            .is_some_and(|t| t.to_lowercase().contains(q))
                    })
                } else {
                    false
                };

            if !matched_entries.is_empty() || title_only_match {
                hits.push(SearchSessionHit {
                    session_id: redacted.session.id.clone(),
                    native_session_id: item.native_session_id.clone(),
                    harness: item.harness.clone(),
                    identity_id: item.identity_id.clone(),
                    title: redacted.session.title.clone(),
                    path: self.display_path(&item.path),
                    updated_at_unix_secs: item.updated_at_unix_secs,
                    matched_entries,
                });
            }
        }

        Ok(json!({
            "total_sessions_scanned": scanned,
            "match_count": hits.len(),
            "matches": hits,
        }))
    }

    fn tool_session_read(&self, args: &Map<String, Value>) -> Result<Value, ToolExecError> {
        let session_id = parse_optional_string(args, "session_id")?;
        let path_str = parse_optional_string(args, "path")?;
        let harness_hint = parse_optional_harness(args, "harness")?;
        if session_id.is_none() && path_str.is_none() {
            return Err(ToolExecError::InvalidParams(
                "session_read requires either 'session_id' or 'path'".to_owned(),
            ));
        }

        let stream_id = parse_optional_string(args, "stream_id")?;
        let from_seq = parse_optional_u64(args, "from_seq")?;
        let include_entries = parse_optional_bool(args, "include_entries", true)?;
        let include_transcript_summary =
            parse_optional_bool(args, "include_transcript_summary", true)?;
        let include_reasoning_text = parse_optional_bool(args, "include_reasoning_text", false)?;
        let limit = parse_optional_usize_alias(args, "limit", "max_entries", 100, 0, 500)?;
        let apply_context_edits = parse_optional_bool(args, "apply_context_edits", true)?;
        let follow_logical_parents = parse_optional_bool(args, "follow_logical_parents", true)?;

        let loaded = self
            .load_session(
                session_id.as_deref(),
                path_str.as_deref(),
                harness_hint.as_ref(),
            )
            .map_err(ToolExecError::Domain)?;

        let (resolved_stream, branch_entries, omitted_entry_ids, replaced_entry_ids) =
            if loaded.redacted.entries.is_empty() {
                (
                    stream_id
                        .clone()
                        .or_else(|| loaded.redacted.streams.first().map(|s| s.id.clone())),
                    Vec::new(),
                    Vec::new(),
                    Vec::new(),
                )
            } else {
                let view = traverse_active_branch(
                    &loaded.redacted,
                    stream_id.as_deref(),
                    apply_context_edits,
                    follow_logical_parents,
                )
                .map_err(ToolExecError::Domain)?;
                let mut sliced = if include_entries {
                    if let Some(min_seq) = from_seq {
                        view.entries
                            .into_iter()
                            .filter(|e| e.base().seq >= min_seq)
                            .take(limit)
                            .collect()
                    } else {
                        let tail_start = view.entries.len().saturating_sub(limit);
                        view.entries[tail_start..].to_vec()
                    }
                } else {
                    Vec::new()
                };
                if !include_reasoning_text {
                    strip_reasoning_blocks(&mut sliced);
                }
                (
                    Some(view.stream.id),
                    sliced,
                    view.omitted_entry_ids,
                    view.replaced_entry_ids,
                )
            };

        let transcript_summary =
            if include_transcript_summary && !loaded.redacted.entries.is_empty() {
                Some(
                    query_transcript(&loaded.redacted, resolved_stream.as_deref())
                        .map_err(ToolExecError::Domain)?,
                )
            } else {
                None
            };

        Ok(json!({
            "harness": loaded.harness,
            "path": self.display_path(&loaded.path),
            "native_session_id": loaded.discovered.as_ref().map(|d| d.native_session_id.clone()),
            "identity_id": loaded.discovered.as_ref().and_then(|d| d.identity_id.clone()),
            "spec_version": loaded.redacted.spec_version,
            "session": loaded.redacted.session,
            "streams": loaded.redacted.streams,
            "resolved_stream_id": resolved_stream,
            "total_entry_count": loaded.redacted.entries.len(),
            "entries": if include_entries { Some(branch_entries) } else { None },
            "omitted_entry_ids": omitted_entry_ids,
            "replaced_entry_ids": replaced_entry_ids,
            "transcript_summary": transcript_summary,
            "incomplete_tail": loaded.incomplete_tail,
            "redaction_summary": loaded.redaction,
        }))
    }

    fn tool_session_handoff(&self, args: &Map<String, Value>) -> Result<Value, ToolExecError> {
        let session_id = parse_optional_string(args, "session_id")?;
        let path_str = parse_optional_string(args, "path")?;
        let harness_hint = parse_optional_harness(args, "harness")?;
        if session_id.is_none() && path_str.is_none() {
            return Err(ToolExecError::InvalidParams(
                "session_handoff requires either 'session_id' or 'path'".to_owned(),
            ));
        }

        let target_harness = parse_optional_harness(args, "target_harness")?;
        let stream_id = parse_optional_string(args, "stream_id")?;
        let explicit_max_entries = args.get("max_entries").filter(|v| !v.is_null()).is_some();
        let max_entries_arg = parse_optional_usize(args, "max_entries", 16, 1, 200)?;
        let max_tokens = parse_optional_usize(args, "max_tokens", 2048, 64, 256_000)?;
        let max_entries = if explicit_max_entries {
            max_entries_arg
        } else if args.get("max_tokens").filter(|v| !v.is_null()).is_some() {
            (max_tokens / 128).clamp(1, 200)
        } else {
            16
        };
        let include_plans = parse_optional_bool(args, "include_plans", true)?;
        let include_diffs = parse_optional_bool(args, "include_diffs", true)?;
        let include_reasoning = parse_optional_bool(args, "include_reasoning", false)?;

        let loaded = self
            .load_session(
                session_id.as_deref(),
                path_str.as_deref(),
                harness_hint.as_ref(),
            )
            .map_err(ToolExecError::Domain)?;

        let mut handoff_opts = HandoffOptions::default();
        handoff_opts.target_harness = target_harness;
        handoff_opts.stream_id = stream_id;
        handoff_opts.max_entries = max_entries;
        handoff_opts.include_reasoning = include_reasoning;

        let mut handoff = build_handoff(&loaded.redacted, &handoff_opts, &self.extensions)
            .map_err(ToolExecError::Domain)?;
        if !include_plans {
            handoff.latest_plan = None;
        }
        if !include_diffs {
            handoff.file_changes.clear();
        }

        Ok(json!({
            "handoff": handoff,
            "incomplete_tail": loaded.incomplete_tail,
            "redaction_summary": loaded.redaction,
        }))
    }

    fn discover_filtered_multi(
        &self,
        harnesses: &[HarnessName],
        identity_filter: Option<&str>,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let mut list = self
            .adapters
            .discover_all(&self.config.search_roots, &self.context)?;
        if !harnesses.is_empty() {
            list.retain(|item| harnesses.iter().any(|h| h == &item.harness));
        }
        if let Some(id) = identity_filter {
            list.retain(|item| item.identity_id.as_deref() == Some(id));
        }
        list.sort_by(|a, b| {
            b.updated_at_unix_secs
                .unwrap_or(0)
                .cmp(&a.updated_at_unix_secs.unwrap_or(0))
                .then_with(|| a.harness.cmp(&b.harness))
                .then_with(|| a.native_session_id.cmp(&b.native_session_id))
                .then_with(|| a.path.cmp(&b.path))
        });
        Ok(list)
    }

    fn build_session_catalog(
        &self,
        harness: Option<HarnessName>,
        identity_id: Option<&str>,
        cwd_filter: Option<&str>,
        since_unix_secs: Option<u64>,
        limit: usize,
        include_metadata: bool,
    ) -> Result<Vec<DiscoveredSessionSummary>, Error> {
        let redactor = self.config.redactor()?;
        let redact_opts = self.config.redact_options();
        let harness_vec: Vec<HarnessName> = harness.into_iter().collect();
        let discovered = self.discover_filtered_multi(&harness_vec, identity_id)?;
        let normalized_cwd_filter = cwd_filter.map(|c| normalize_lexical_path(Path::new(c)));

        let mut out = Vec::new();
        for item in discovered
            .into_iter()
            .take(self.config.max_discovered_sessions)
        {
            if out.len() >= limit {
                break;
            }
            if let Some(since) = since_unix_secs
                && let Some(mtime) = item.updated_at_unix_secs
                && mtime < since
            {
                continue;
            }

            let mut summary = DiscoveredSessionSummary {
                session_id: item.native_session_id.clone(),
                native_session_id: item.native_session_id.clone(),
                harness: item.harness.clone(),
                identity_id: item.identity_id.clone(),
                path: self.display_path(&item.path),
                updated_at_unix_secs: item.updated_at_unix_secs,
                size_bytes: item.size_bytes,
                is_compressed: item.is_compressed,
                title: None,
                cwd: None,
                updated_at: None,
                stream_count: None,
                entry_count: None,
                incomplete_tail: None,
                decode_error: None,
            };

            let need_decode = include_metadata
                || normalized_cwd_filter.is_some()
                || (since_unix_secs.is_some() && item.updated_at_unix_secs.is_none());

            if need_decode {
                match self.adapters.read(&item.harness, &item.path, &self.context) {
                    Ok(decoded) => {
                        if let Some(since) = since_unix_secs
                            && item.updated_at_unix_secs.is_none()
                        {
                            let doc_secs = decoded
                                .session
                                .session
                                .updated_at
                                .as_deref()
                                .and_then(|s| parse_rfc3339_unix_secs(s).ok());
                            if doc_secs.is_some_and(|s| s < since) {
                                continue;
                            }
                        }

                        let raw_cwd = decoded.session.session.workspace.cwd.clone();
                        match redactor.redact_session(&decoded.session, &redact_opts) {
                            Ok((redacted, _)) => {
                                if let Some(filter_path) = &normalized_cwd_filter {
                                    let red_cwd = normalize_lexical_path(Path::new(
                                        &redacted.session.workspace.cwd,
                                    ));
                                    let orig_cwd = normalize_lexical_path(Path::new(&raw_cwd));
                                    if !red_cwd.starts_with(filter_path)
                                        && !orig_cwd.starts_with(filter_path)
                                    {
                                        continue;
                                    }
                                }
                                if include_metadata {
                                    summary.session_id = redacted.session.id.clone();
                                    summary.title = redacted.session.title.clone();
                                    summary.cwd = Some(redacted.session.workspace.cwd.clone());
                                    summary.updated_at = redacted.session.updated_at.clone();
                                    summary.stream_count = Some(redacted.streams.len());
                                    summary.entry_count = Some(redacted.entries.len());
                                    summary.incomplete_tail = decoded.incomplete_tail;
                                }
                            }
                            Err(err) => {
                                if normalized_cwd_filter.is_some() {
                                    continue;
                                }
                                summary.decode_error = Some(err.message);
                            }
                        }
                    }
                    Err(err) => {
                        if normalized_cwd_filter.is_some() {
                            continue;
                        }
                        summary.decode_error = Some(err.message);
                    }
                }
            }

            out.push(summary);
        }
        Ok(out)
    }

    fn load_session_by_id(&self, id: &str) -> Result<LoadedRedactedSession, Error> {
        self.load_session(Some(id), None, None)
    }

    fn load_session(
        &self,
        session_id: Option<&str>,
        explicit_path: Option<&str>,
        harness_hint: Option<&HarnessName>,
    ) -> Result<LoadedRedactedSession, Error> {
        let redactor = self.config.redactor()?;
        let redact_opts = self.config.redact_options();
        let harness_filter: Vec<HarnessName> = harness_hint.cloned().into_iter().collect();
        let discovered = self.discover_filtered_multi(&harness_filter, None)?;

        if let Some(raw_path) = explicit_path {
            let path = PathBuf::from(raw_path);
            self.verify_path_allowed(&path)?;

            let matched_discovered = discovered.iter().find(|d| d.path == path).cloned();
            let harness = if let Some(h) = harness_hint {
                h.clone()
            } else if let Some(d) = &matched_discovered {
                d.harness.clone()
            } else if let Some(h) = self.infer_harness_for_path(&path) {
                h
            } else {
                return Err(Error::validation(
                    "HARNESS_UNDETERMINED",
                    format!(
                        "unable to infer harness for explicit path '{}'; pass 'harness' explicitly",
                        self.display_path(&path)
                    ),
                ));
            };

            let decoded = self.adapters.read(&harness, &path, &self.context)?;
            let (redacted, redaction) = redactor.redact_session(&decoded.session, &redact_opts)?;
            return Ok(LoadedRedactedSession {
                discovered: matched_discovered,
                harness,
                path,
                redacted,
                redaction,
                incomplete_tail: decoded.incomplete_tail,
            });
        }

        let target_id = session_id.ok_or_else(|| {
            Error::validation("MISSING_SESSION_SELECTOR", "session_id or path is required")
        })?;

        if let Some(direct) = discovered
            .iter()
            .find(|d| d.native_session_id == target_id)
            .cloned()
        {
            let decoded = self
                .adapters
                .read(&direct.harness, &direct.path, &self.context)?;
            let (redacted, redaction) = redactor.redact_session(&decoded.session, &redact_opts)?;
            return Ok(LoadedRedactedSession {
                path: direct.path.clone(),
                harness: direct.harness.clone(),
                discovered: Some(direct),
                redacted,
                redaction,
                incomplete_tail: decoded.incomplete_tail,
            });
        }

        for item in discovered
            .into_iter()
            .take(self.config.max_discovered_sessions)
        {
            let Ok(decoded) = self.adapters.read(&item.harness, &item.path, &self.context) else {
                continue;
            };
            if decoded.session.session.id == target_id
                || decoded.session.session.origin.native_session_id.as_deref() == Some(target_id)
            {
                let (redacted, redaction) =
                    redactor.redact_session(&decoded.session, &redact_opts)?;
                return Ok(LoadedRedactedSession {
                    path: item.path.clone(),
                    harness: item.harness.clone(),
                    discovered: Some(item),
                    redacted,
                    redaction,
                    incomplete_tail: decoded.incomplete_tail,
                });
            }
        }

        Err(Error::new(
            agent_session_schema::ErrorKind::IoError,
            "SESSION_NOT_FOUND",
            format!("no discovered session matched id '{target_id}'"),
        ))
    }

    fn verify_path_allowed(&self, path: &Path) -> Result<(), Error> {
        let mut roots: Vec<&PathBuf> = Vec::new();
        for harness_roots in self.config.search_roots.values() {
            roots.extend(harness_roots);
        }
        if roots.is_empty() {
            return Err(Error::validation(
                "NO_SEARCH_ROOTS_CONFIGURED",
                "explicit path reads are refused when search_roots is empty",
            ));
        }

        let lexical_target = normalize_lexical_path(path);
        let canonical_target = std::fs::canonicalize(path).ok();

        for root in roots {
            let lexical_root = normalize_lexical_path(root);
            if lexical_target.starts_with(&lexical_root) {
                if let (Some(ct), Ok(cr)) = (&canonical_target, std::fs::canonicalize(root)) {
                    if ct.starts_with(&cr) {
                        return Ok(());
                    }
                    return Err(Error::validation(
                        "PATH_SYMLINK_ESCAPE",
                        "resolved path escapes configured search_roots via symlink",
                    ));
                }
                return Ok(());
            }
            if let (Some(ct), Ok(cr)) = (&canonical_target, std::fs::canonicalize(root))
                && ct.starts_with(&cr)
            {
                return Ok(());
            }
        }

        Err(Error::validation(
            "PATH_OUTSIDE_SEARCH_ROOTS",
            "requested path is outside configured MCP search_roots",
        ))
    }

    fn infer_harness_for_path(&self, path: &Path) -> Option<HarnessName> {
        let norm_path = normalize_lexical_path(path);
        for (harness, roots) in &self.config.search_roots {
            for root in roots {
                if norm_path.starts_with(normalize_lexical_path(root)) {
                    return Some(harness.clone());
                }
            }
        }
        None
    }

    fn display_path(&self, path: &Path) -> String {
        let raw = path.to_string_lossy().into_owned();
        if !self.config.redact_home_paths {
            return raw;
        }
        let home = env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(|os| os.to_string_lossy().into_owned());
        sanitize_home_path(&raw, home.as_deref())
    }
}

enum ToolExecError {
    InvalidParams(String),
    Domain(Error),
}

fn handle_initialize(params: Option<&Value>) -> Value {
    let requested = params
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str);
    let negotiated = requested
        .filter(|v| SUPPORTED_PROTOCOL_VERSIONS.contains(v))
        .unwrap_or(MCP_PROTOCOL_VERSION);

    json!({
        "protocolVersion": negotiated,
        "capabilities": {
            "tools": {
                "listChanged": false
            },
            "resources": {
                "subscribe": false,
                "listChanged": false
            }
        },
        "serverInfo": {
            "name": "agent-session-mcp",
            "version": env!("CARGO_PKG_VERSION")
        },
        "instructions": "Read-only cross-harness Agent Session MCP server. Discovery, redacted search, branch recall, and handoffs are enabled; all mutations are disabled."
    })
}

fn handle_tools_list() -> Value {
    json!({
        "tools": [
            {
                "name": "session_list",
                "description": "Discover and list normalized native and canonical Agent Sessions across configured harnesses (read-only).",
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "cwd": {
                            "type": "string",
                            "description": "Optional workspace directory prefix filter."
                        },
                        "harness": {
                            "type": "string",
                            "description": "Optional harness filter (codex, claude-code, agy, pi, t3code, strix, kilo, or x-*)."
                        },
                        "identity": {
                            "type": "string",
                            "description": "Optional agent-shim identity filter."
                        },
                        "identity_id": {
                            "type": "string",
                            "description": "Alias for identity."
                        },
                        "since": {
                            "type": ["string", "integer"],
                            "description": "Optional RFC 3339 timestamp or unix seconds minimum cutoff."
                        },
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 500,
                            "default": 50
                        },
                        "include_metadata": {
                            "type": "boolean",
                            "default": true
                        }
                    }
                }
            },
            {
                "name": "session_search",
                "description": "Search across discovered Agent Sessions using text queries and/or Trilean filter predicates with strict secret redaction (read-only).",
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "query": {
                            "type": "string",
                            "description": "Case-insensitive substring search over redacted titles and entry payloads."
                        },
                        "predicate": {
                            "description": "Structured condition object or Trilean predicate passed to filter_entries."
                        },
                        "filter": {
                            "description": "Alias for predicate."
                        },
                        "harnesses": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "harness": { "type": "string" },
                        "kinds": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "entry_kind": { "type": "string" },
                        "identity": { "type": "string" },
                        "identity_id": { "type": "string" },
                        "limit": {
                            "type": "integer",
                            "minimum": 1,
                            "maximum": 200,
                            "default": 20
                        }
                    }
                }
            },
            {
                "name": "session_read",
                "description": "Read a strictly redacted Agent Session summary, active branch entries, and transcript query view (read-only).",
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "session_id": { "type": "string" },
                        "path": { "type": "string" },
                        "harness": { "type": "string" },
                        "stream_id": { "type": "string" },
                        "from_seq": { "type": "integer", "minimum": 0 },
                        "limit": { "type": "integer", "minimum": 0, "maximum": 500, "default": 100 },
                        "max_entries": { "type": "integer", "minimum": 0, "maximum": 500 },
                        "include_reasoning_text": { "type": "boolean", "default": false },
                        "include_entries": { "type": "boolean", "default": true },
                        "include_transcript_summary": { "type": "boolean", "default": true },
                        "apply_context_edits": { "type": "boolean", "default": true },
                        "follow_logical_parents": { "type": "boolean", "default": true }
                    }
                }
            },
            {
                "name": "session_handoff",
                "description": "Build a redacted, target-budgeted structured handoff bundle for continuing work in another harness (read-only).",
                "annotations": {
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                },
                "inputSchema": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "session_id": { "type": "string" },
                        "path": { "type": "string" },
                        "harness": { "type": "string" },
                        "target_harness": { "type": "string" },
                        "stream_id": { "type": "string" },
                        "max_entries": { "type": "integer", "minimum": 1, "maximum": 200, "default": 16 },
                        "max_tokens": { "type": "integer", "minimum": 64, "maximum": 256000 },
                        "include_plans": { "type": "boolean", "default": true },
                        "include_diffs": { "type": "boolean", "default": true },
                        "include_reasoning": { "type": "boolean", "default": false }
                    }
                }
            }
        ]
    })
}

fn handle_resources_list() -> Value {
    json!({
        "resources": [
            {
                "uri": RESOURCE_URI_SESSIONS,
                "name": "Agent Sessions Catalog",
                "description": "Redacted catalog of discovered Agent Sessions across configured harnesses.",
                "mimeType": "application/json"
            }
        ]
    })
}

fn handle_resource_templates_list() -> Value {
    json!({
        "resourceTemplates": [
            {
                "uriTemplate": RESOURCE_TEMPLATE_SESSION,
                "name": "Agent Session Document",
                "description": "Redacted canonical Agent Session JSON document addressed by canonical or native session ID.",
                "mimeType": "application/json"
            }
        ]
    })
}

fn tool_success(structured: Value) -> Value {
    let text = serde_json::to_string_pretty(&structured).unwrap_or_else(|_| "{}".to_owned());
    json!({
        "content": [{
            "type": "text",
            "text": text
        }],
        "structuredContent": structured,
        "isError": false
    })
}

fn tool_error(err: &Error) -> Value {
    let payload = json!({
        "error": error_data(err)
    });
    let text = serde_json::to_string_pretty(&payload).unwrap_or_else(|_| err.message.clone());
    json!({
        "content": [{
            "type": "text",
            "text": text
        }],
        "structuredContent": payload,
        "isError": true
    })
}

fn error_data(err: &Error) -> Value {
    json!({
        "kind": err.kind,
        "code": err.code,
        "message": err.message,
    })
}

fn strip_reasoning_blocks(entries: &mut [SessionEntry]) {
    for entry in entries {
        match entry {
            SessionEntry::AssistantMessage(msg) => {
                msg.content
                    .retain(|b| !matches!(b, ContentBlock::Reasoning(_)));
            }
            SessionEntry::UserMessage(msg) => {
                msg.content
                    .retain(|b| !matches!(b, ContentBlock::Reasoning(_)));
            }
            _ => {}
        }
    }
}

fn parse_optional_string(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<String>, ToolExecError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => {
            if s.trim().is_empty() {
                Err(ToolExecError::InvalidParams(format!(
                    "parameter '{key}' must not be blank"
                )))
            } else {
                Ok(Some(s.clone()))
            }
        }
        Some(_) => Err(ToolExecError::InvalidParams(format!(
            "parameter '{key}' must be a string"
        ))),
    }
}

fn parse_optional_string_alias(
    args: &Map<String, Value>,
    primary: &str,
    alias: &str,
) -> Result<Option<String>, ToolExecError> {
    match parse_optional_string(args, primary)? {
        Some(v) => Ok(Some(v)),
        None => parse_optional_string(args, alias),
    }
}

fn parse_optional_string_list(
    args: &Map<String, Value>,
    array_key: &str,
    scalar_key: &str,
) -> Result<Vec<String>, ToolExecError> {
    let mut out = Vec::new();
    match args.get(array_key) {
        None | Some(Value::Null) => {}
        Some(Value::Array(items)) => {
            for item in items {
                let Some(s) = item.as_str() else {
                    return Err(ToolExecError::InvalidParams(format!(
                        "parameter '{array_key}' elements must be strings"
                    )));
                };
                if s.trim().is_empty() {
                    return Err(ToolExecError::InvalidParams(format!(
                        "parameter '{array_key}' elements must not be blank"
                    )));
                }
                out.push(s.to_owned());
            }
        }
        Some(_) => {
            return Err(ToolExecError::InvalidParams(format!(
                "parameter '{array_key}' must be an array of strings"
            )));
        }
    }
    if let Some(single) = parse_optional_string(args, scalar_key)?
        && !out.contains(&single)
    {
        out.push(single);
    }
    Ok(out)
}

fn parse_optional_harness(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<HarnessName>, ToolExecError> {
    let Some(raw) = parse_optional_string(args, key)? else {
        return Ok(None);
    };
    HarnessName::parse(raw)
        .map(Some)
        .map_err(|err| ToolExecError::InvalidParams(err.message))
}

fn parse_optional_harness_list(
    args: &Map<String, Value>,
    array_key: &str,
    scalar_key: &str,
) -> Result<Vec<HarnessName>, ToolExecError> {
    let raw = parse_optional_string_list(args, array_key, scalar_key)?;
    let mut out = Vec::with_capacity(raw.len());
    for s in raw {
        let h = HarnessName::parse(s).map_err(|err| ToolExecError::InvalidParams(err.message))?;
        if !out.contains(&h) {
            out.push(h);
        }
    }
    Ok(out)
}

fn parse_optional_bool(
    args: &Map<String, Value>,
    key: &str,
    default: bool,
) -> Result<bool, ToolExecError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(ToolExecError::InvalidParams(format!(
            "parameter '{key}' must be a boolean"
        ))),
    }
}

fn parse_optional_u64(args: &Map<String, Value>, key: &str) -> Result<Option<u64>, ToolExecError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
            ToolExecError::InvalidParams(format!(
                "parameter '{key}' must be a non-negative integer"
            ))
        }),
        Some(_) => Err(ToolExecError::InvalidParams(format!(
            "parameter '{key}' must be an integer"
        ))),
    }
}

fn parse_optional_usize(
    args: &Map<String, Value>,
    key: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, ToolExecError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Number(n)) => {
            let Some(val) = n.as_u64() else {
                return Err(ToolExecError::InvalidParams(format!(
                    "parameter '{key}' must be a non-negative integer"
                )));
            };
            let val_usize = usize::try_from(val).map_err(|_| {
                ToolExecError::InvalidParams(format!("parameter '{key}' exceeds usize range"))
            })?;
            if val_usize < min || val_usize > max {
                return Err(ToolExecError::InvalidParams(format!(
                    "parameter '{key}' must be between {min} and {max}"
                )));
            }
            Ok(val_usize)
        }
        Some(_) => Err(ToolExecError::InvalidParams(format!(
            "parameter '{key}' must be an integer"
        ))),
    }
}

fn parse_optional_usize_alias(
    args: &Map<String, Value>,
    primary: &str,
    alias: &str,
    default: usize,
    min: usize,
    max: usize,
) -> Result<usize, ToolExecError> {
    if args.get(primary).filter(|v| !v.is_null()).is_some() {
        return parse_optional_usize(args, primary, default, min, max);
    }
    if args.get(alias).filter(|v| !v.is_null()).is_some() {
        return parse_optional_usize(args, alias, default, min, max);
    }
    Ok(default)
}

fn parse_optional_since(
    args: &Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, ToolExecError> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n.as_u64().map(Some).ok_or_else(|| {
            ToolExecError::InvalidParams(format!(
                "parameter '{key}' must be a non-negative unix timestamp"
            ))
        }),
        Some(Value::String(s)) => parse_rfc3339_unix_secs(s)
            .map(Some)
            .map_err(|msg| ToolExecError::InvalidParams(format!("invalid '{key}': {msg}"))),
        Some(_) => Err(ToolExecError::InvalidParams(format!(
            "parameter '{key}' must be an RFC 3339 timestamp string or unix seconds integer"
        ))),
    }
}

fn parse_rfc3339_unix_secs(raw: &str) -> Result<u64, &'static str> {
    let trimmed = raw.trim();
    let (date_part, time_part) = trimmed
        .split_once('T')
        .or_else(|| trimmed.split_once('t'))
        .ok_or("expected YYYY-MM-DDTHH:MM:SSZ")?;
    let mut date_iter = date_part.split('-');
    let year: i64 = date_iter
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("invalid year")?;
    let month: i64 = date_iter
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("invalid month")?;
    let day: i64 = date_iter
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("invalid day")?;
    if date_iter.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return Err("date components out of range");
    }

    let (hms_raw, offset_secs): (&str, i64) = if let Some(stripped) = time_part
        .strip_suffix('Z')
        .or_else(|| time_part.strip_suffix('z'))
    {
        (stripped, 0)
    } else if let Some(pos) = time_part.rfind(['+', '-']) {
        let (left, tz) = time_part.split_at(pos);
        let sign = if tz.starts_with('-') { -1 } else { 1 };
        let (tz_h_str, tz_m_str) = tz[1..].split_once(':').ok_or("invalid timezone offset")?;
        let tz_h: i64 = tz_h_str.parse().map_err(|_| "invalid timezone hour")?;
        let tz_m: i64 = tz_m_str.parse().map_err(|_| "invalid timezone minute")?;
        if tz_h > 23 || tz_m > 59 {
            return Err("timezone offset out of range");
        }
        (left, sign * (tz_h * 3600 + tz_m * 60))
    } else {
        return Err("missing UTC Z or +/-HH:MM timezone offset");
    };

    let hms_no_frac = hms_raw.split('.').next().unwrap_or(hms_raw);
    let mut t_iter = hms_no_frac.split(':');
    let hour: i64 = t_iter
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("invalid hour")?;
    let minute: i64 = t_iter
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("invalid minute")?;
    let second: i64 = t_iter
        .next()
        .and_then(|s| s.parse().ok())
        .ok_or("invalid second")?;
    if t_iter.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return Err("time components out of range");
    }

    let days = days_from_civil(year, month, day);
    let unix = days * 86_400 + hour * 3600 + minute * 60 + second - offset_secs;
    u64::try_from(unix).map_err(|_| "timestamp precedes unix epoch")
}

const fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m_adj = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m_adj + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn normalize_lexical_path(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !normalized.pop() {
                    normalized.push(component.as_os_str());
                }
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn sanitize_home_path(raw: &str, env_home: Option<&str>) -> String {
    if let Some(home) = env_home
        && !home.is_empty()
        && let Some(rest) = raw.strip_prefix(home)
    {
        if rest.is_empty() {
            return "~".to_owned();
        }
        if rest.starts_with('/') || rest.starts_with('\\') {
            return format!("~{rest}");
        }
    }
    for prefix in ["/home/", "/Users/"] {
        if let Some(after_prefix) = raw.strip_prefix(prefix) {
            if let Some(slash_idx) = after_prefix.find('/') {
                return format!("~{}", &after_prefix[slash_idx..]);
            }
            return "~".to_owned();
        }
    }
    raw.to_owned()
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_nibble(bytes[i + 1]), hex_nibble(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const fn hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn entry_search_text(entry: &SessionEntry) -> String {
    let Ok(val) = serde_json::to_value(entry) else {
        return String::new();
    };
    let mut parts: Vec<String> = Vec::new();
    collect_strings_excluding(&val, &mut parts);
    let unique: BTreeSet<String> = parts
        .into_iter()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect();
    unique.into_iter().collect::<Vec<_>>().join(" | ")
}

fn collect_strings_excluding(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Array(arr) => {
            for item in arr {
                collect_strings_excluding(item, out);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                if matches!(
                    k.as_str(),
                    "id" | "stream_id"
                        | "parent_id"
                        | "logical_parent_id"
                        | "timestamp"
                        | "completed_at"
                        | "origin"
                        | "signature"
                        | "encrypted_content"
                ) {
                    continue;
                }
                collect_strings_excluding(v, out);
            }
        }
        _ => {}
    }
}
