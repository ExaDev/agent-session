//! WebAssembly bindings (`wasm-bindgen`) for Agent Session Tier-1 sans-I/O operations.
//!
//! Exposes [`SessionRegistry`], [`StreamDecoder`], and stateless API functions backed by pure-Rust
//! [`core_api`] with zero filesystem, SQLite, or subprocess dependencies.

// Localized allowance strictly for macro-generated `#[wasm_bindgen]` extern glue; zero manual
// `unsafe` blocks are permitted in this crate.
#![allow(unsafe_code)]

pub mod core_api;
pub mod ts_types;

use crate::core_api::{CoreSessionRegistry, CoreStreamDecoder, WasmErrorEnvelope};
use agent_session_schema::{Error, ErrorKind};
use serde::Serialize;
use std::cell::RefCell;
use wasm_bindgen::prelude::*;

thread_local! {
    static ERROR_CLASS: RefCell<Option<js_sys::Function>> = const { RefCell::new(None) };
}

/// Registers the JS `AgentSessionError` class injected by `wasm-npm`'s generated `index.js`.
#[wasm_bindgen(js_name = registerErrorClasses)]
pub fn register_error_classes(agent_session_error: js_sys::Function) {
    ERROR_CLASS.with(|cell| {
        *cell.borrow_mut() = Some(agent_session_error);
    });
}

fn build_js_error(envelope: &WasmErrorEnvelope) -> JsValue {
    let kind_str = serde_json::to_value(envelope.kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "codec_error".to_owned());

    if let Some(ctor) = ERROR_CLASS.with(|cell| cell.borrow().clone()) {
        let args = js_sys::Array::new();
        args.push(&JsValue::from_str(&envelope.message));
        args.push(&JsValue::from_str(&envelope.code));
        args.push(&JsValue::from_str(&kind_str));
        args.push(&JsValue::from_bool(envelope.recoverable));
        match &envelope.path {
            Some(path) => args.push(&JsValue::from_str(path)),
            None => args.push(&JsValue::UNDEFINED),
        };
        if let Ok(instance) = js_sys::Reflect::construct(&ctor, &args) {
            return instance;
        }
    }

    let json = envelope.to_json_string();
    let js_err = js_sys::Error::new(&json);
    let obj: &JsValue = js_err.as_ref();
    let _ = js_sys::Reflect::set(
        obj,
        &JsValue::from_str("code"),
        &JsValue::from_str(&envelope.code),
    );
    let _ = js_sys::Reflect::set(
        obj,
        &JsValue::from_str("kind"),
        &JsValue::from_str(&kind_str),
    );
    let _ = js_sys::Reflect::set(
        obj,
        &JsValue::from_str("recoverable"),
        &JsValue::from_bool(envelope.recoverable),
    );
    if let Some(ref path) = envelope.path {
        let _ = js_sys::Reflect::set(obj, &JsValue::from_str("path"), &JsValue::from_str(path));
    }
    js_err.into()
}

fn schema_err_to_js(err: Error) -> JsValue {
    build_js_error(&WasmErrorEnvelope::from_schema_error(&err))
}

fn simple_err_to_js(code: &str, kind: ErrorKind, message: String) -> JsValue {
    build_js_error(&WasmErrorEnvelope {
        code: code.to_owned(),
        kind,
        message,
        path: None,
        recoverable: matches!(kind, ErrorKind::LockContentionDeferred),
    })
}

fn js_to_json_str(input: &JsValue, label: &str) -> Result<String, JsValue> {
    if input.is_undefined() || input.is_function() || input.is_symbol() {
        return Err(simple_err_to_js(
            "INVALID_JS_INPUT",
            ErrorKind::ValidationError,
            format!("{label} must be a JSON string or plain JSON value"),
        ));
    }
    if let Some(s) = input.as_string() {
        return Ok(s);
    }
    match js_sys::JSON::stringify(input) {
        Ok(js_str) => {
            let rust_str = String::from(js_str);
            if rust_str == "undefined" {
                return Err(simple_err_to_js(
                    "INVALID_JS_INPUT",
                    ErrorKind::ValidationError,
                    format!("{label} serialized to undefined; expected JSON value"),
                ));
            }
            Ok(rust_str)
        }
        Err(err) => {
            let msg = err
                .as_string()
                .or_else(|| {
                    js_sys::Reflect::get(&err, &JsValue::from_str("message"))
                        .ok()
                        .and_then(|v| v.as_string())
                })
                .unwrap_or_else(|| "failed serializing JS value".to_owned());
            Err(simple_err_to_js(
                "INVALID_JS_INPUT",
                ErrorKind::ValidationError,
                format!("{label}: {msg}"),
            ))
        }
    }
}

fn opt_js_to_json_str(input: &JsValue, label: &str) -> Result<Option<String>, JsValue> {
    if input.is_undefined() || input.is_null() {
        return Ok(None);
    }
    js_to_json_str(input, label).map(Some)
}

fn serialize_to_js<T: Serialize>(value: &T) -> Result<JsValue, JsValue> {
    let json = serde_json::to_string(value).map_err(|err| {
        simple_err_to_js(
            "WASM_SERIALIZE_ERROR",
            ErrorKind::CodecError,
            format!("failed serializing result JSON: {err}"),
        )
    })?;
    js_sys::JSON::parse(&json).map_err(|err| {
        let msg = err
            .as_string()
            .unwrap_or_else(|| "JSON.parse failed inside WASM wrapper".to_owned());
        simple_err_to_js("WASM_JSON_PARSE_ERROR", ErrorKind::CodecError, msg)
    })
}

/// Stateful registry compiling schemas, manifests, crosswalks, and redaction rules once per session context.
#[wasm_bindgen(js_name = SessionRegistry)]
pub struct SessionRegistry {
    inner: CoreSessionRegistry,
}

impl Default for SessionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[wasm_bindgen(js_class = SessionRegistry)]
impl SessionRegistry {
    /// Creates an empty [`SessionRegistry`] with default resource limits and built-in redaction rules.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: CoreSessionRegistry::new(),
        }
    }

    /// Validates and registers a `HarnessExtensionManifest` offline.
    #[wasm_bindgen(js_name = registerManifest, unchecked_return_type = "Record<string, unknown>")]
    pub fn register_manifest(
        &mut self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        manifest: &JsValue,
        source_uri: Option<String>,
        expected_sha256: Option<String>,
    ) -> Result<JsValue, JsValue> {
        let raw = js_to_json_str(manifest, "manifest")?;
        let parsed = self
            .inner
            .register_manifest_json(&raw, source_uri.as_deref(), expected_sha256.as_deref())
            .map_err(schema_err_to_js)?;
        serialize_to_js(&parsed)
    }

    /// Registers an offline Draft 2020-12 schema under `uri` after verifying `$dynamicAnchor` portability.
    #[wasm_bindgen(js_name = registerSchema)]
    pub fn register_schema(
        &mut self,
        uri: &str,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] schema: &JsValue,
        expected_sha256: Option<String>,
    ) -> Result<(), JsValue> {
        let raw = js_to_json_str(schema, "schema")?;
        self.inner
            .register_schema_json(uri, &raw, expected_sha256.as_deref())
            .map_err(schema_err_to_js)
    }

    /// Stages a declarative `crossmap` specification locally under `spec_uri`.
    #[wasm_bindgen(js_name = stageCrosswalk)]
    pub fn stage_crosswalk(
        &mut self,
        spec_uri: &str,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        crosswalk: &JsValue,
    ) -> Result<(), JsValue> {
        let raw = js_to_json_str(crosswalk, "crosswalk")?;
        self.inner
            .stage_crosswalk_json(spec_uri, &raw)
            .map_err(schema_err_to_js)
    }

    /// Loads custom redaction pattern rules from a JSON bundle object or array.
    #[wasm_bindgen(js_name = addRedactionBundle)]
    pub fn add_redaction_bundle(
        &mut self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown> | unknown[]")]
        bundle: &JsValue,
    ) -> Result<(), JsValue> {
        let raw = js_to_json_str(bundle, "bundle")?;
        self.inner
            .add_redaction_bundle_json(&raw)
            .map_err(schema_err_to_js)
    }

    /// Validates an `AgentSession` document against core schemas and optional composed extension schema URI.
    #[wasm_bindgen(js_name = validateSession, unchecked_return_type = "ValidationReport")]
    pub fn validate_session(
        &self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        document: &JsValue,
        composed_schema_uri: Option<String>,
        #[wasm_bindgen(unchecked_param_type = "ValidateSessionOptions | undefined")]
        options: &JsValue,
    ) -> Result<JsValue, JsValue> {
        let doc_raw = js_to_json_str(document, "document")?;
        let opts_raw = opt_js_to_json_str(options, "options")?;
        let report = self
            .inner
            .validate_session(
                &doc_raw,
                composed_schema_uri.as_deref(),
                opts_raw.as_deref(),
            )
            .map_err(schema_err_to_js)?;
        serialize_to_js(&report)
    }

    /// Validates a single stream frame using registered manifests and optional composed stream schema URI.
    #[wasm_bindgen(js_name = validateStreamFrame, unchecked_return_type = "Record<string, unknown>")]
    pub fn validate_stream_frame(
        &self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] frame: &JsValue,
        composed_stream_schema_uri: Option<String>,
    ) -> Result<JsValue, JsValue> {
        let raw = js_to_json_str(frame, "frame")?;
        let parsed = self
            .inner
            .validate_stream_frame(&raw, composed_stream_schema_uri.as_deref())
            .map_err(schema_err_to_js)?;
        serialize_to_js(&parsed)
    }

    /// Encodes a canonical `AgentSession` into `target_harness` native structures using this registry.
    #[wasm_bindgen(js_name = encodeNativeTranscript, unchecked_return_type = "Record<string, unknown>")]
    pub fn encode_native_transcript(
        &self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        session: &JsValue,
        target_harness: &str,
        #[wasm_bindgen(unchecked_param_type = "Partial<LowerOptions> | undefined")]
        options: &JsValue,
    ) -> Result<JsValue, JsValue> {
        let session_raw = js_to_json_str(session, "session")?;
        let opts_raw = opt_js_to_json_str(options, "options")?;
        let out = self
            .inner
            .encode_native_transcript(&session_raw, target_harness, opts_raw.as_deref())
            .map_err(schema_err_to_js)?;
        serialize_to_js(&out)
    }

    /// Converts an `AgentSession` or `NativeSessionPayload` into `target_harness` native structures using this registry.
    #[wasm_bindgen(js_name = convertSession, unchecked_return_type = "Record<string, unknown>")]
    pub fn convert_session(
        &self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] input: &JsValue,
        target_harness: &str,
        #[wasm_bindgen(unchecked_param_type = "Partial<LowerOptions> | undefined")]
        options: &JsValue,
    ) -> Result<JsValue, JsValue> {
        let input_raw = js_to_json_str(input, "input")?;
        let opts_raw = opt_js_to_json_str(options, "options")?;
        let out = self
            .inner
            .convert_session(&input_raw, target_harness, opts_raw.as_deref())
            .map_err(schema_err_to_js)?;
        serialize_to_js(&out)
    }

    /// Lowers or tunnels an `AgentSession` according to `options`.
    #[wasm_bindgen(js_name = lowerSession, unchecked_return_type = "LowerSessionResult")]
    pub fn lower_session(
        &self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        session: &JsValue,
        #[wasm_bindgen(unchecked_param_type = "HarnessName | LowerOptions")] options: &JsValue,
    ) -> Result<JsValue, JsValue> {
        let session_raw = js_to_json_str(session, "session")?;
        let opts_raw = js_to_json_str(options, "options")?;
        let res = self
            .inner
            .lower_session(&session_raw, &opts_raw)
            .map_err(schema_err_to_js)?;
        serialize_to_js(&res)
    }

    /// Builds a structured cross-harness handoff bundle using registered extension manifests.
    #[wasm_bindgen(js_name = buildHandoff, unchecked_return_type = "Record<string, unknown>")]
    pub fn build_handoff(
        &self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        session: &JsValue,
        #[wasm_bindgen(unchecked_param_type = "HandoffOptions | undefined")] options: &JsValue,
    ) -> Result<JsValue, JsValue> {
        let session_raw = js_to_json_str(session, "session")?;
        let opts_raw = opt_js_to_json_str(options, "options")?;
        let bundle = self
            .inner
            .build_handoff(&session_raw, opts_raw.as_deref())
            .map_err(schema_err_to_js)?;
        serialize_to_js(&bundle)
    }

    /// Sanitizes secrets, home paths, and cryptographic blocks using registered redaction bundles.
    #[wasm_bindgen(js_name = redactSession, unchecked_return_type = "RedactSessionResult")]
    pub fn redact_session(
        &self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        session: &JsValue,
        #[wasm_bindgen(unchecked_param_type = "RedactOptions | undefined")] options: &JsValue,
    ) -> Result<JsValue, JsValue> {
        let session_raw = js_to_json_str(session, "session")?;
        let opts_raw = opt_js_to_json_str(options, "options")?;
        let res = self
            .inner
            .redact_session(&session_raw, opts_raw.as_deref())
            .map_err(schema_err_to_js)?;
        serialize_to_js(&res)
    }

    /// Verifies `session.extensions` declarations against registered manifests.
    #[wasm_bindgen(js_name = enforceRequiredExtensions, unchecked_return_type = "string[]")]
    pub fn enforce_required_extensions(
        &self,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        session: &JsValue,
        allow_lossy_override: Option<bool>,
    ) -> Result<JsValue, JsValue> {
        let session_raw = js_to_json_str(session, "session")?;
        let optional = self
            .inner
            .enforce_required_extensions(&session_raw, allow_lossy_override.unwrap_or(false))
            .map_err(schema_err_to_js)?;
        serialize_to_js(&optional)
    }

    /// Runs a registered extension's declarative `crossmap` mapping from native record to IR JSON.
    #[wasm_bindgen(js_name = mapNativeToIr, unchecked_return_type = "Record<string, unknown>")]
    pub fn map_native_to_ir(
        &self,
        harness_id: &str,
        #[wasm_bindgen(unchecked_param_type = "CrosswalkMappingScope")] scope: &str,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")]
        native_doc: &JsValue,
    ) -> Result<JsValue, JsValue> {
        let raw = js_to_json_str(native_doc, "nativeDoc")?;
        let out = self
            .inner
            .map_native_to_ir(harness_id, scope, &raw)
            .map_err(schema_err_to_js)?;
        serialize_to_js(&out)
    }

    /// Runs a registered extension's inverse declarative `crossmap` mapping from IR JSON to native record.
    #[wasm_bindgen(js_name = mapIrToNative, unchecked_return_type = "Record<string, unknown>")]
    pub fn map_ir_to_native(
        &self,
        harness_id: &str,
        #[wasm_bindgen(unchecked_param_type = "CrosswalkMappingScope")] scope: &str,
        #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] ir_doc: &JsValue,
    ) -> Result<JsValue, JsValue> {
        let raw = js_to_json_str(ir_doc, "irDoc")?;
        let out = self
            .inner
            .map_ir_to_native(harness_id, scope, &raw)
            .map_err(schema_err_to_js)?;
        serialize_to_js(&out)
    }

    /// Resolves a native tool name into its canonical tool identifier if mapped by a registered manifest.
    #[wasm_bindgen(js_name = resolveToolToCanonical)]
    #[must_use]
    pub fn resolve_tool_to_canonical(&self, harness_id: &str, native_tool: &str) -> Option<String> {
        self.inner
            .resolve_tool_to_canonical(harness_id, native_tool)
            .map(|c| c.as_str().to_owned())
    }

    /// Resolves a canonical tool name into a manifest's primary native tool identifier.
    #[wasm_bindgen(js_name = resolveToolToNative)]
    #[must_use]
    pub fn resolve_tool_to_native(&self, harness_id: &str, canonical_tool: &str) -> Option<String> {
        self.inner
            .resolve_tool_to_native(harness_id, canonical_tool)
    }
}

/// Incremental bounded JSONL stream decoder handling split UTF-8/line tail boundaries safely.
#[wasm_bindgen(js_name = StreamDecoder)]
pub struct StreamDecoder {
    inner: CoreStreamDecoder,
}

impl Default for StreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

#[wasm_bindgen(js_class = StreamDecoder)]
impl StreamDecoder {
    /// Creates a new incremental stream decoder with canonical resource limits.
    #[wasm_bindgen(constructor)]
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: CoreStreamDecoder::new(),
        }
    }

    /// Pushes one raw JSONL chunk into the decoder, returning decoded frames and any partial tail.
    #[wasm_bindgen(js_name = pushChunk, unchecked_return_type = "DecodedStreamBatch")]
    pub fn push_chunk(&mut self, chunk: &str) -> Result<JsValue, JsValue> {
        let batch = self.inner.push_chunk(chunk).map_err(schema_err_to_js)?;
        serialize_to_js(&batch)
    }

    /// Returns incomplete trailing line state when waiting on more bytes, or `null` when flushed cleanly.
    #[wasm_bindgen(js_name = incompleteTail, unchecked_return_type = "IncompleteTail | null")]
    #[must_use]
    pub fn incomplete_tail(&self) -> JsValue {
        match self.inner.incomplete_tail() {
            Some(tail) => serialize_to_js(&tail).unwrap_or(JsValue::NULL),
            None => JsValue::NULL,
        }
    }
}

// ---------------------------------------------------------------------------
// Stateless Portable JS API Entrypoints
// ---------------------------------------------------------------------------

/// 1. Validates an `AgentSession` document strictly offline against default schemas.
#[wasm_bindgen(js_name = validateSession, unchecked_return_type = "ValidationReport")]
pub fn validate_session(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] document: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "ValidateSessionOptions | undefined")] options: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(document, "document")?;
    let opts_raw = opt_js_to_json_str(options, "options")?;
    let report = core_api::validate_session(&raw, opts_raw.as_deref()).map_err(schema_err_to_js)?;
    serialize_to_js(&report)
}

/// 2. Validates a `HarnessExtensionManifest` offline including embedded Draft 2020-12 sub-schemas.
#[wasm_bindgen(js_name = validateManifest, unchecked_return_type = "Record<string, unknown>")]
pub fn validate_manifest(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] manifest: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(manifest, "manifest")?;
    let parsed = core_api::validate_manifest(&raw).map_err(schema_err_to_js)?;
    serialize_to_js(&parsed)
}

/// 3. Validates a single `StreamFrame` JSON value offline against `agent-session-stream.schema.json`.
#[wasm_bindgen(js_name = validateStreamFrame, unchecked_return_type = "Record<string, unknown>")]
pub fn validate_stream_frame(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] frame: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(frame, "frame")?;
    let parsed = core_api::validate_stream_frame(&raw).map_err(schema_err_to_js)?;
    serialize_to_js(&parsed)
}

/// 4. Decodes an in-memory `NativeSessionPayload` into canonical IR and fidelity diagnostics.
#[wasm_bindgen(js_name = decodeNativeTranscript, unchecked_return_type = "Record<string, unknown>")]
pub fn decode_native_transcript(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] payload: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(payload, "payload")?;
    let decoded = core_api::decode_native_transcript(&raw).map_err(schema_err_to_js)?;
    serialize_to_js(&decoded)
}

/// 5. Encodes a canonical `AgentSession` into `target_harness` native structures.
#[wasm_bindgen(js_name = encodeNativeTranscript, unchecked_return_type = "Record<string, unknown>")]
pub fn encode_native_transcript(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] session: &JsValue,
    target_harness: &str,
    #[wasm_bindgen(unchecked_param_type = "Partial<LowerOptions> | undefined")] options: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(session, "session")?;
    let opts_raw = opt_js_to_json_str(options, "options")?;
    let encoded = core_api::encode_native_transcript(&raw, target_harness, opts_raw.as_deref())
        .map_err(schema_err_to_js)?;
    serialize_to_js(&encoded)
}

/// 6. Converts either a canonical `AgentSession` or `NativeSessionPayload` into `target_harness` native structures.
#[wasm_bindgen(js_name = convertSession, unchecked_return_type = "Record<string, unknown>")]
pub fn convert_session(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] input: &JsValue,
    target_harness: &str,
    #[wasm_bindgen(unchecked_param_type = "Partial<LowerOptions> | undefined")] options: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(input, "input")?;
    let opts_raw = opt_js_to_json_str(options, "options")?;
    let converted = core_api::convert_session(&raw, target_harness, opts_raw.as_deref())
        .map_err(schema_err_to_js)?;
    serialize_to_js(&converted)
}

/// Lowers or tunnels an `AgentSession` targeting the configured destination harness.
#[wasm_bindgen(js_name = lowerSession, unchecked_return_type = "LowerSessionResult")]
pub fn lower_session(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] session: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "HarnessName | LowerOptions")] options: &JsValue,
) -> Result<JsValue, JsValue> {
    let session_raw = js_to_json_str(session, "session")?;
    let opts_raw = js_to_json_str(options, "options")?;
    let res = core_api::lower_session(&session_raw, &opts_raw).map_err(schema_err_to_js)?;
    serialize_to_js(&res)
}

/// Traverses the active branch of an `AgentSession` with optional `context_edit` materialization.
#[wasm_bindgen(js_name = traverseActiveBranch, unchecked_return_type = "Record<string, unknown>")]
pub fn traverse_active_branch(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] session: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "TraverseBranchOptions | undefined")] options: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(session, "session")?;
    let opts_raw = opt_js_to_json_str(options, "options")?;
    let view =
        core_api::traverse_active_branch(&raw, opts_raw.as_deref()).map_err(schema_err_to_js)?;
    serialize_to_js(&view)
}

/// 8. Computes normalized cross-harness transcript metrics (`userRequest`, `toolsThisTurn`, `latestToolCall`).
#[wasm_bindgen(js_name = queryTranscript, unchecked_return_type = "Record<string, unknown>")]
pub fn query_transcript(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] session: &JsValue,
    stream_id: Option<String>,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(session, "session")?;
    let res = core_api::query_transcript(&raw, stream_id.as_deref()).map_err(schema_err_to_js)?;
    serialize_to_js(&res)
}

/// 9. Extracts all canonical `PermissionEventEntry` records from a session in sequence order.
#[wasm_bindgen(js_name = extractPermissionEvents, unchecked_return_type = "Array<Record<string, unknown>>")]
pub fn extract_permission_events(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] session: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(session, "session")?;
    let events = core_api::extract_permission_events(&raw).map_err(schema_err_to_js)?;
    serialize_to_js(&events)
}

/// 10. Filters an array of `SessionEntry` objects using a three-valued `trilean` predicate tree.
#[wasm_bindgen(js_name = filterEntries, unchecked_return_type = "Array<Record<string, unknown>>")]
pub fn filter_entries(
    #[wasm_bindgen(unchecked_param_type = "string | Array<Record<string, unknown>>")]
    entries: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] predicate: &JsValue,
) -> Result<JsValue, JsValue> {
    let entries_raw = js_to_json_str(entries, "entries")?;
    let pred_raw = js_to_json_str(predicate, "predicate")?;
    let matched = core_api::filter_entries(&entries_raw, &pred_raw).map_err(schema_err_to_js)?;
    serialize_to_js(&matched)
}

/// 11. Computes structural entry, stream, leaf, and sync cursor differences between two sessions.
#[wasm_bindgen(js_name = diffSessions, unchecked_return_type = "Record<string, unknown>")]
pub fn diff_sessions(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] left: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] right: &JsValue,
) -> Result<JsValue, JsValue> {
    let left_raw = js_to_json_str(left, "left")?;
    let right_raw = js_to_json_str(right, "right")?;
    let diff = core_api::diff_sessions(&left_raw, &right_raw).map_err(schema_err_to_js)?;
    serialize_to_js(&diff)
}

/// 12. Extracts a structured cross-harness handoff summary bundle with predicted degradations.
#[wasm_bindgen(js_name = buildHandoff, unchecked_return_type = "Record<string, unknown>")]
pub fn build_handoff(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] session: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "HandoffOptions | undefined")] options: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(session, "session")?;
    let opts_raw = opt_js_to_json_str(options, "options")?;
    let handoff = core_api::build_handoff(&raw, opts_raw.as_deref()).map_err(schema_err_to_js)?;
    serialize_to_js(&handoff)
}

/// 13. Redacts secrets, home directory paths, and cryptographic reasoning fields cleanly.
#[wasm_bindgen(js_name = redactSession, unchecked_return_type = "RedactSessionResult")]
pub fn redact_session(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] session: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "RedactOptions | undefined")] options: &JsValue,
    #[wasm_bindgen(
        unchecked_param_type = "string | Record<string, unknown> | unknown[] | undefined"
    )]
    rule_bundle: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(session, "session")?;
    let opts_raw = opt_js_to_json_str(options, "options")?;
    let bundle_raw = opt_js_to_json_str(rule_bundle, "ruleBundle")?;
    let res = core_api::redact_session(&raw, opts_raw.as_deref(), bundle_raw.as_deref())
        .map_err(schema_err_to_js)?;
    serialize_to_js(&res)
}

/// Computes an echo-free `SyncPlan` using peer snapshots and the Bidirectional Projection Ledger.
#[wasm_bindgen(js_name = planDeltaSync, unchecked_return_type = "Record<string, unknown>")]
pub fn plan_delta_sync(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] session: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "string | Array<Record<string, unknown>>")]
    peers: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown> | undefined")]
    ledger: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "ConflictPolicy | undefined")] conflict_policy: Option<
        String,
    >,
) -> Result<JsValue, JsValue> {
    let session_raw = js_to_json_str(session, "session")?;
    let peers_raw = js_to_json_str(peers, "peers")?;
    let ledger_raw = opt_js_to_json_str(ledger, "ledger")?;
    let plan = core_api::plan_delta_sync(
        &session_raw,
        &peers_raw,
        ledger_raw.as_deref(),
        conflict_policy.as_deref(),
    )
    .map_err(schema_err_to_js)?;
    serialize_to_js(&plan)
}

/// Materializes an ordered array or JSONL string of `StreamFrame`s into a complete `AgentSession`.
#[wasm_bindgen(js_name = materializeStreamFrames, unchecked_return_type = "Record<string, unknown>")]
pub fn materialize_stream_frames(
    #[wasm_bindgen(unchecked_param_type = "string | Array<Record<string, unknown>>")]
    frames: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(frames, "frames")?;
    let session = core_api::materialize_stream_frames(&raw).map_err(schema_err_to_js)?;
    serialize_to_js(&session)
}

/// Compacts stream frames atomically into canonical 7-frame header order.
#[wasm_bindgen(js_name = compactStreamFrames, unchecked_return_type = "Array<Record<string, unknown>>")]
pub fn compact_stream_frames(
    #[wasm_bindgen(unchecked_param_type = "string | Array<Record<string, unknown>>")]
    frames: &JsValue,
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown> | undefined")]
    archive_tunnel: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(frames, "frames")?;
    let tunnel_raw = opt_js_to_json_str(archive_tunnel, "archiveTunnel")?;
    let compacted =
        core_api::compact_stream_frames(&raw, tunnel_raw.as_deref()).map_err(schema_err_to_js)?;
    serialize_to_js(&compacted)
}

/// Unpacks and checksum-verifies an `agent-session.envelope.v1` tunnel envelope into an `AgentSession`.
#[wasm_bindgen(js_name = unpackTunnelEnvelope, unchecked_return_type = "Record<string, unknown>")]
pub fn unpack_tunnel_envelope(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] envelope: &JsValue,
) -> Result<JsValue, JsValue> {
    let raw = js_to_json_str(envelope, "envelope")?;
    let unpacked = core_api::unpack_tunnel_envelope(&raw).map_err(schema_err_to_js)?;
    serialize_to_js(&unpacked)
}

/// Computes the deterministic content fingerprint of a `SessionEntry` for sync echo detection.
#[wasm_bindgen(js_name = entryContentFingerprint)]
pub fn entry_content_fingerprint(
    #[wasm_bindgen(unchecked_param_type = "string | Record<string, unknown>")] entry: &JsValue,
) -> Result<String, JsValue> {
    let raw = js_to_json_str(entry, "entry")?;
    core_api::entry_content_fingerprint(&raw).map_err(schema_err_to_js)
}

/// Serializes any JSON value into deterministic RFC 8785 Canonical JSON text.
#[wasm_bindgen(js_name = canonicalJson)]
pub fn canonical_json(
    #[wasm_bindgen(unchecked_param_type = "unknown")] value: &JsValue,
) -> Result<String, JsValue> {
    let raw = js_to_json_str(value, "value")?;
    core_api::canonical_json(&raw).map_err(schema_err_to_js)
}

/// Computes lowercase hex SHA-256 over the RFC 8785 Canonical JSON representation of a value.
#[wasm_bindgen(js_name = sha256CanonicalJson)]
pub fn sha256_canonical(
    #[wasm_bindgen(unchecked_param_type = "unknown")] value: &JsValue,
) -> Result<String, JsValue> {
    let raw = js_to_json_str(value, "value")?;
    core_api::sha256_canonical(&raw).map_err(schema_err_to_js)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use crate::core_api::{self, CoreSessionRegistry, CoreStreamDecoder, WasmErrorEnvelope};
    use agent_session_codecs::NativeSessionPayload;
    use agent_session_schema::{AgentSession, ErrorKind};
    use serde_json::{Value, json};

    const CODEX_EXAMPLE: &str = include_str!("../../../../examples/codex.agent-session.json");
    const CLAUDE_EXAMPLE: &str =
        include_str!("../../../../examples/claude-code.agent-session.json");
    const KILO_EXAMPLE: &str = include_str!("../../../../examples/kilo.agent-session.json");
    const CORE_STREAM_EXAMPLE: &str =
        include_str!("../../../../examples/session-stream.agent-session.jsonl");
    const X_CURSOR_EXT: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session-ext.json");
    const X_CURSOR_SCHEMA: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session.schema.json");
    const X_CURSOR_SESSION: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session.json");

    #[test]
    fn stateless_validation_and_structured_error_envelopes_work() {
        let report = core_api::validate_session(CODEX_EXAMPLE, None).unwrap();
        assert!(report.valid);
        assert_eq!(report.spec_version, "1.0.0");
        assert_eq!(report.source_harness.as_str(), "codex");
        assert!(report.entry_count > 0);

        let manifest = core_api::validate_manifest(X_CURSOR_EXT).unwrap();
        assert_eq!(manifest.harness_id.as_str(), "x-cursor");

        let first_frame_line = CORE_STREAM_EXAMPLE
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap();
        let frame = core_api::validate_stream_frame(first_frame_line).unwrap();
        let frame_json = serde_json::to_string(&frame).unwrap();
        assert!(frame_json.contains("\"header\""));

        let err = core_api::validate_session(r#"{"spec_version":"0.0.0"}"#, None).unwrap_err();
        let envelope = WasmErrorEnvelope::from_schema_error(&err);
        assert_eq!(envelope.kind, ErrorKind::ValidationError);
        assert!(!envelope.recoverable);
        let env_val: Value = serde_json::from_str(&envelope.to_json_string()).unwrap();
        assert!(env_val.get("code").is_some());
        assert!(env_val.get("kind").is_some());
        assert!(env_val.get("message").is_some());
        assert!(env_val.get("recoverable").is_some());
    }

    #[test]
    fn stateless_codec_round_trip_lowering_and_tunnel_work() {
        let encoded_codex =
            core_api::encode_native_transcript(CODEX_EXAMPLE, "codex", None).unwrap();
        let payload_json = serde_json::to_string(&encoded_codex.native).unwrap();
        let decoded = core_api::decode_native_transcript(&payload_json).unwrap();
        assert_eq!(decoded.session.session.origin.harness.as_str(), "codex");

        // convert_session handles both canonical AgentSession and NativeSessionPayload directly.
        let cc_from_ir = core_api::convert_session(CLAUDE_EXAMPLE, "claude-code", None).unwrap();
        let cc_payload_json = serde_json::to_string(&cc_from_ir.native).unwrap();
        let to_kilo = core_api::convert_session(
            &cc_payload_json,
            "kilo",
            Some(r#"{"tunnel_policy":"force"}"#),
        )
        .unwrap();
        assert!(to_kilo.fidelity_report.lossless);
        let kilo_payload_json = serde_json::to_string(&to_kilo.native).unwrap();
        let recovered = core_api::convert_session(&kilo_payload_json, "claude-code", None).unwrap();
        assert!(recovered.fidelity_report.lossless);
        match (&cc_from_ir.native, &recovered.native) {
            (NativeSessionPayload::ClaudeCode(orig), NativeSessionPayload::ClaudeCode(back)) => {
                assert_eq!(orig.main_jsonl, back.main_jsonl);
            }
            _ => panic!("expected ClaudeCode native payloads"),
        }

        // Strict lossless lower refusal triggers StrictLosslessRefusal envelope cleanly.
        let refusal = core_api::lower_session(
            CODEX_EXAMPLE,
            r#"{"target_harness":"pi","strict_lossless":true,"tunnel_policy":"disabled"}"#,
        )
        .unwrap_err();
        let ref_env = WasmErrorEnvelope::from_schema_error(&refusal);
        assert_eq!(ref_env.kind, ErrorKind::StrictLosslessRefusal);
        assert!(!ref_env.recoverable);
    }

    #[test]
    fn stateless_query_filter_diff_handoff_redact_stream_sync_and_canonical_work() {
        let traversed = core_api::traverse_active_branch(CODEX_EXAMPLE, None).unwrap();
        assert!(!traversed.entries.is_empty());

        let q = core_api::query_transcript(CODEX_EXAMPLE, None).unwrap();
        assert!(q.user_request.is_some());
        assert!(q.latest_tool_call.is_some());

        let session: AgentSession = serde_json::from_str(CODEX_EXAMPLE).unwrap();
        let entries_json = serde_json::to_string(&session.entries).unwrap();
        let pred = json!({
            "kind": "textCompare",
            "op": "equals",
            "left": { "kind": "reference", "key": "kind" },
            "right": { "kind": "textLiteral", "value": "user_message" }
        })
        .to_string();
        let filtered = core_api::filter_entries(&entries_json, &pred).unwrap();
        assert!(!filtered.is_empty());
        assert!(filtered.iter().all(|e| e.kind() == "user_message"));

        let fp = core_api::entry_content_fingerprint(
            &serde_json::to_string(&session.entries[0]).unwrap(),
        )
        .unwrap();
        assert_eq!(fp.len(), 64);

        let diff = core_api::diff_sessions(CODEX_EXAMPLE, KILO_EXAMPLE).unwrap();
        assert!(!diff.identical);

        let handoff =
            core_api::build_handoff(CODEX_EXAMPLE, Some(r#"{"target_harness":"pi"}"#)).unwrap();
        assert!(!handoff.recent_entries.is_empty());

        let mut modified = session.clone();
        modified.session.workspace.cwd = "/home/bob/project".to_owned();
        let modified_json = serde_json::to_string(&modified).unwrap();
        let bundle = json!([{
            "id": "custom.pairing",
            "description": "Custom secret",
            "pattern": "SECRET-[0-9]{6}",
            "replacement": "[REDACTED:CUSTOM]"
        }])
        .to_string();
        let redacted = core_api::redact_session(&modified_json, None, Some(&bundle)).unwrap();
        assert_eq!(
            redacted.session.session.workspace.cwd,
            "/home/<redacted>/project"
        );
        assert!(redacted.summary.pattern_replacements >= 1);

        // Incremental streaming + partial tail + materialize + compact.
        let mut decoder = CoreStreamDecoder::new();
        let mid = CORE_STREAM_EXAMPLE.len() / 2;
        let b1 = decoder.push_chunk(&CORE_STREAM_EXAMPLE[..mid]).unwrap();
        assert!(b1.incomplete_tail.is_some() || decoder.incomplete_tail().is_some());
        let b2 = decoder.push_chunk(&CORE_STREAM_EXAMPLE[mid..]).unwrap();
        assert!(decoder.incomplete_tail().is_none());
        let mut all_frames = b1.frames;
        all_frames.extend(b2.frames);
        let frames_json = serde_json::to_string(&all_frames).unwrap();
        let materialized = core_api::materialize_stream_frames(&frames_json).unwrap();
        assert!(!materialized.entries.is_empty());
        let compacted = core_api::compact_stream_frames(&frames_json, None).unwrap();
        assert_eq!(compacted.len(), all_frames.len());

        // Plan delta sync empty peers => no-op.
        let plan = core_api::plan_delta_sync(CODEX_EXAMPLE, "[]", None, None).unwrap();
        assert!(plan.is_noop);

        // Canonical JSON + SHA-256.
        let canon = core_api::canonical_json(r#"{"b":1.0,"a":-0.0}"#).unwrap();
        assert_eq!(canon, r#"{"a":0,"b":1}"#);
        let hash = core_api::sha256_canonical(r#"{"b":1.0,"a":-0.0}"#).unwrap();
        assert_eq!(hash.len(), 64);
    }

    #[test]
    fn extract_permission_events_and_resource_limits_envelopes_work() {
        let mut doc: Value = serde_json::from_str(CLAUDE_EXAMPLE).unwrap();
        let entries = doc["entries"].as_array_mut().unwrap();
        let next_seq = entries.len() as u64;
        entries.push(json!({
            "id": "cc-perm-1",
            "stream_id": "main",
            "seq": next_seq,
            "timestamp": "2026-10-05T09:19:00Z",
            "kind": "permission_event",
            "action": "file_write",
            "target": "tests/test_db.py",
            "allow": true,
            "scope": "conversation",
            "origin": {
                "harness": "claude-code",
                "native_id": "perm-1",
                "native_type": "permission"
            }
        }));
        let doc_str = doc.to_string();
        assert!(core_api::validate_session(&doc_str, None).unwrap().valid);

        let perms = core_api::extract_permission_events(&doc_str).unwrap();
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].base.id, "cc-perm-1");
        assert_eq!(perms[0].allow, Some(true));
        assert_eq!(perms[0].target.as_deref(), Some("tests/test_db.py"));

        // Resource bounds: nesting depth > 500 and array length > 65_536 produce ResourceLimitExceeded.
        let mut deep = json!(0);
        for _ in 0..505 {
            deep = json!([deep]);
        }
        let err_depth = core_api::validate_session(&deep.to_string(), None).unwrap_err();
        let env_depth = WasmErrorEnvelope::from_schema_error(&err_depth);
        assert_eq!(env_depth.kind, ErrorKind::ResourceLimitExceeded);
        assert!(!env_depth.recoverable);

        let wide = json!(vec![0u8; 65_537]);
        let err_arr = core_api::validate_session(&wide.to_string(), None).unwrap_err();
        let env_arr = WasmErrorEnvelope::from_schema_error(&err_arr);
        assert_eq!(env_arr.kind, ErrorKind::ResourceLimitExceeded);
        assert!(!env_arr.recoverable);
    }

    #[test]
    fn registry_handles_composed_schemas_crosswalk_and_required_extension_policy() {
        const X_CURSOR_SPEC_URI: &str =
            "https://example.com/agent-session/extensions/x-cursor-bubbles.crosswalk.json";

        let mut reg = CoreSessionRegistry::new();

        // Registering X_CURSOR_EXT before staging its referenced spec_uri must fail offline.
        let err_unstaged = reg
            .register_manifest_json(
                X_CURSOR_EXT,
                Some("./x-cursor.agent-session-ext.json"),
                None,
            )
            .unwrap_err();
        assert_eq!(err_unstaged.code, "UNSTAGED_MAPPING_SPEC_URI");

        // Stage the crosswalk at the exact spec_uri declared in X_CURSOR_EXT, then register cleanly.
        let crosswalk = json!({
            "source": "x-cursor-native",
            "target": "agent-session-ir",
            "rules": [
                { "op": "move", "from": "bubbleId", "to": "id" },
                { "op": "codec", "from": "rawTool", "to": "canonicalTool", "codec": "tool_alias:x-cursor" }
            ]
        })
        .to_string();
        reg.stage_crosswalk_json(X_CURSOR_SPEC_URI, &crosswalk)
            .unwrap();

        reg.register_manifest_json(
            X_CURSOR_EXT,
            Some("./x-cursor.agent-session-ext.json"),
            None,
        )
        .unwrap();
        reg.register_schema_json(
            "https://example.com/agent-session/extensions/x-cursor.agent-session.schema.json",
            X_CURSOR_SCHEMA,
            None,
        )
        .unwrap();

        let report = reg
            .validate_session(
                X_CURSOR_SESSION,
                Some("https://example.com/agent-session/extensions/x-cursor.agent-session.schema.json"),
                None,
            )
            .unwrap();
        assert!(report.valid);
        assert!(report.optional_unknown_extensions.is_empty());

        let req_opt = reg
            .enforce_required_extensions(X_CURSOR_SESSION, false)
            .unwrap();
        assert!(req_opt.is_empty());

        // Relative $dynamicAnchor schema is rejected offline cleanly.
        let bad_schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/bad.json",
            "$defs": {
                "Foo": { "type": "object" },
                "ExtState": {
                    "$dynamicAnchor": "extHarnessStateMap",
                    "properties": { "x-foo": { "$ref": "#/$defs/Foo" } }
                }
            }
        })
        .to_string();
        let err = reg
            .register_schema_json("https://example.com/bad.json", &bad_schema, None)
            .unwrap_err();
        assert_eq!(err.code, "RELATIVE_DYNAMIC_ANCHOR_REF");

        assert_eq!(
            reg.resolve_tool_to_canonical("x-cursor", "run_terminal_cmd")
                .map(|c| c.as_str().to_owned()),
            Some("shell".to_owned())
        );

        let ir_out = reg
            .map_native_to_ir(
                "x-cursor",
                "entry",
                r#"{"bubbleId":"b1","rawTool":"run_terminal_cmd"}"#,
            )
            .unwrap();
        assert_eq!(ir_out["id"], "b1");
        assert_eq!(ir_out["canonicalTool"], "shell");

        let back = reg
            .map_ir_to_native("x-cursor", "entry", &ir_out.to_string())
            .unwrap();
        assert_eq!(back["bubbleId"], "b1");
        assert_eq!(back["rawTool"], "run_terminal_cmd");
    }
}
