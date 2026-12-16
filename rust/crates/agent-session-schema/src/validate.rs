//! Offline Draft 2020-12 core, `$dynamicRef` composed, and two-pass manifest validation.

use crate::error::Error;
use crate::extension::HarnessExtensionManifest;
use crate::limits::{ResourceLimits, check_json_limits};
use crate::names::{
    BuiltinCanonicalTool, BuiltinDegradationCode, BuiltinHarness,
    is_valid_extension_degradation_code, is_valid_extension_harness_name,
    is_valid_extension_tool_name,
};
use crate::registry::ExtensionRegistry;
use crate::types::{
    CANONICAL_EXTENSION_SCHEMA_ID, CANONICAL_SESSION_SCHEMA_ID, CANONICAL_STREAM_SCHEMA_ID,
};
use jsonschema::{Draft, Registry, Validator};
use serde_json::{Map, Value};

/// Validation options controlling extension resolution policy.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct SchemaValidateOptions {
    /// When `false` (default), unresolved declared extension URIs fail strictly offline.
    pub allow_unresolved_optional_extensions: bool,
    /// When `true`, allows documents declaring `required: true` extensions without local manifests.
    pub allow_unknown_required_extensions: bool,
}

impl SchemaValidateOptions {
    /// Creates strict default validation options (no implicit network fetches, `required: true` enforced).
    #[must_use]
    pub fn strict() -> Self {
        Self::default()
    }

    /// Allows core Pass 1 validation to proceed when optional (`required: false`)
    /// extensions only declare remote URIs not staged in [`ExtensionRegistry`].
    #[must_use]
    pub const fn with_allow_unresolved_optional_extensions(mut self, allow: bool) -> Self {
        self.allow_unresolved_optional_extensions = allow;
        self
    }

    /// Configures whether `required: true` extensions missing a local manifest are ignored.
    #[must_use]
    pub const fn with_allow_unknown_required_extensions(mut self, allow: bool) -> Self {
        self.allow_unknown_required_extensions = allow;
        self
    }
}

fn compile_schema(schema: &Value, registry: &ExtensionRegistry) -> Result<Validator, Error> {
    let mut options = jsonschema::options()
        .with_draft(Draft::Draft202012)
        .with_retriever(registry.retriever());
    if let Some(id) = schema.get("$id").and_then(Value::as_str) {
        options = options.with_base_uri(id);
    }
    options.build(schema).map_err(|err| {
        Error::validation(
            "SCHEMA_COMPILATION_FAILED",
            format!("failed compiling Draft 2020-12 schema: {err}"),
        )
    })
}

fn validate_with_compiled(validator: &Validator, instance: &Value) -> Result<(), Error> {
    validator.validate(instance).map_err(|err| {
        let ptr = err.instance_path().to_string();
        let out = Error::validation("SCHEMA_VALIDATION_FAILED", err.to_string());
        if ptr.is_empty() {
            out
        } else {
            out.with_path(ptr)
        }
    })
}

/// Checks Draft 2020-12 `$dynamicAnchor` override portability (`$id#/$defs/...` instead of `#/$defs/...`).
pub fn check_dynamic_anchor_ref_portability(schema: &Value) -> Result<(), Error> {
    let mut stack = vec![(schema, false, String::new())];
    while let Some((node, inside_anchor, path)) = stack.pop() {
        if let Value::Object(map) = node {
            let enters_anchor = inside_anchor || map.contains_key("$dynamicAnchor");
            if enters_anchor
                && let Some(Value::String(ref_uri)) = map.get("$ref")
                && ref_uri.starts_with('#')
            {
                let err_path = if path.is_empty() {
                    "/$ref".to_owned()
                } else {
                    format!("{path}/$ref")
                };
                return Err(Error::validation(
                    "RELATIVE_DYNAMIC_ANCHOR_REF",
                    format!(
                        "$dynamicAnchor override uses non-portable relative $ref '{ref_uri}'; must use full '<$id>#/$defs/...' URI"
                    ),
                )
                .with_path(err_path));
            }
            for (k, v) in map {
                let next_path = format!("{path}/{k}");
                stack.push((v, enters_anchor, next_path));
            }
        } else if let Value::Array(items) = node {
            for (idx, item) in items.iter().enumerate() {
                stack.push((item, inside_anchor, format!("{path}/{idx}")));
            }
        }
    }
    Ok(())
}

/// Meta-validates an embedded sub-schema strictly offline against JSON Schema Draft 2020-12.
pub fn meta_validate_draft202012_offline(
    subschema: &Value,
    context_path: &str,
) -> Result<(), Error> {
    if let Some(Value::String(meta_uri)) = subschema.get("$schema")
        && meta_uri != "https://json-schema.org/draft/2020-12/schema"
        && meta_uri != "https://json-schema.org/draft/2020-12/schema#"
    {
        return Err(Error::validation(
            "UNSUPPORTED_EMBEDDED_META_SCHEMA",
            format!("embedded subschema declares unsupported offline $schema '{meta_uri}'"),
        )
        .with_path(context_path));
    }
    let empty_reg = Registry::new().prepare().map_err(|err| {
        Error::validation(
            "META_REGISTRY_INIT_ERROR",
            format!("failed preparing offline meta registry: {err}"),
        )
    })?;
    jsonschema::meta::options()
        .with_registry(&empty_reg)
        .validate(subschema)
        .map_err(|err| {
            Error::validation(
                "EMBEDDED_SCHEMA_INVALID",
                format!("embedded subschema failed Draft 2020-12 meta-schema validation: {err}"),
            )
            .with_path(context_path)
        })
}

/// Validates reserved namespace invariants across core/extension harness IDs, tools, and degradation codes.
fn validate_document_namespaces(doc: &Value) -> Result<(), Error> {
    let Some(root) = doc.as_object() else {
        return Ok(());
    };
    if let Some(Value::Object(exts)) = root.get("extensions") {
        for key in exts.keys() {
            if BuiltinHarness::from_str_opt(key).is_some() || !is_valid_extension_harness_name(key)
            {
                return Err(Error::validation(
                    "INVALID_EXTENSION_HARNESS_NAME",
                    format!("extension key '{key}' violates reserved namespace"),
                )
                .with_path(format!("/extensions/{key}")));
            }
        }
    }
    if let Some(Value::Object(hstate)) = root.get("harness_state") {
        for key in hstate.keys() {
            if BuiltinHarness::from_str_opt(key).is_none() && !is_valid_extension_harness_name(key)
            {
                return Err(Error::validation(
                    "INVALID_EXTENSION_HARNESS_NAME",
                    format!("harness_state key '{key}' must be built-in or namespaced 'x-*' / '<domain>:<slug>'"),
                )
                .with_path(format!("/harness_state/{key}")));
            }
        }
    }
    if let Some(Value::Array(entries)) = root.get("entries") {
        for (idx, entry) in entries.iter().enumerate() {
            let Some(obj) = entry.as_object() else {
                continue;
            };
            if let Some(harness) = obj
                .get("origin")
                .and_then(|o| o.get("harness"))
                .and_then(Value::as_str)
                && BuiltinHarness::from_str_opt(harness).is_none()
                && !is_valid_extension_harness_name(harness)
            {
                return Err(Error::validation(
                    "INVALID_EXTENSION_HARNESS_NAME",
                    format!("origin.harness '{harness}' violates reserved namespace"),
                )
                .with_path(format!("/entries/{idx}/origin/harness")));
            }
            if let Some(tool) = obj.get("canonical_tool").and_then(Value::as_str)
                && BuiltinCanonicalTool::from_str_opt(tool).is_none()
                && !is_valid_extension_tool_name(tool)
            {
                return Err(Error::validation(
                    "INVALID_CANONICAL_TOOL_NAME",
                    format!("canonical_tool '{tool}' violates reserved namespace"),
                )
                .with_path(format!("/entries/{idx}/canonical_tool")));
            }
        }
    }
    if let Some(Value::Array(notices)) = root
        .get("fidelity_report")
        .and_then(|fr| fr.get("degradations"))
    {
        for (idx, notice) in notices.iter().enumerate() {
            if let Some(code) = notice.get("code").and_then(Value::as_str)
                && BuiltinDegradationCode::from_str_opt(code).is_none()
                && !is_valid_extension_degradation_code(code)
            {
                return Err(Error::validation(
                    "INVALID_DEGRADATION_CODE",
                    format!("degradation code '{code}' violates reserved X_* namespace"),
                )
                .with_path(format!("/fidelity_report/degradations/{idx}/code")));
            }
        }
    }
    Ok(())
}

fn check_extension_digest_pins(
    ext_id: &str,
    decl: &Map<String, Value>,
    manifest_uri: Option<&str>,
    schema_uri: Option<&str>,
    registry: &ExtensionRegistry,
) -> Result<(), Error> {
    let Some(Value::Object(cfg)) = decl.get("config") else {
        return Ok(());
    };
    if let Some(Value::String(pin)) = cfg.get("manifest_sha256").or_else(|| cfg.get("sha256")) {
        let lookup_key = manifest_uri.unwrap_or(ext_id);
        if registry.get_manifest(lookup_key).is_some() {
            registry.verify_manifest_sha256(lookup_key, pin)?;
        } else if registry.get_manifest(ext_id).is_some() {
            registry.verify_manifest_sha256(ext_id, pin)?;
        }
    }
    if let Some(Value::String(pin)) = cfg.get("schema_sha256")
        && let Some(uri) = schema_uri
        && registry.get_schema(uri).is_some()
    {
        registry.verify_schema_sha256(uri, pin)?;
    }
    Ok(())
}

fn run_two_pass_manifest_checks(
    doc: &Value,
    registry: &ExtensionRegistry,
    options: &SchemaValidateOptions,
) -> Result<(), Error> {
    let Some(Value::Object(extensions)) = doc.get("extensions") else {
        return Ok(());
    };

    for (ext_id, decl_val) in extensions {
        let Some(decl) = decl_val.as_object() else {
            continue;
        };
        let is_required = decl
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let manifest_uri = decl.get("manifest").and_then(Value::as_str);
        let schema_uri = decl.get("schema").and_then(Value::as_str);

        if let Some(s_uri) = schema_uri
            && registry.get_schema(s_uri).is_none()
            && !options.allow_unresolved_optional_extensions
        {
            if is_required && !options.allow_unknown_required_extensions {
                return Err(Error::required_extension(
                    "REQUIRED_EXTENSION_UNRESOLVED",
                    format!(
                        "required extension '{ext_id}' schema '{s_uri}' is unavailable offline"
                    ),
                )
                .with_path(format!("/extensions/{ext_id}/schema")));
            }
            if !is_required {
                return Err(Error::validation(
                    "EXTENSION_FETCH_FORBIDDEN",
                    format!(
                        "implicit fetch forbidden offline for extension '{ext_id}' schema '{s_uri}'"
                    ),
                )
                .with_path(format!("/extensions/{ext_id}/schema")));
            }
        }

        let resolved_manifest = manifest_uri
            .and_then(|uri| registry.get_manifest(uri))
            .or_else(|| registry.get_manifest(ext_id));

        let Some(manifest) = resolved_manifest else {
            if is_required && !options.allow_unknown_required_extensions {
                return Err(Error::required_extension(
                    "REQUIRED_EXTENSION_UNRESOLVED",
                    format!(
                        "required extension '{ext_id}' has no registered HarnessExtensionManifest offline"
                    ),
                )
                .with_path(format!("/extensions/{ext_id}")));
            }
            if manifest_uri.is_some() && !options.allow_unresolved_optional_extensions {
                return Err(Error::validation(
                    "EXTENSION_FETCH_FORBIDDEN",
                    format!(
                        "implicit fetch forbidden offline for extension '{ext_id}' manifest '{}'",
                        manifest_uri.unwrap_or_default()
                    ),
                )
                .with_path(format!("/extensions/{ext_id}/manifest")));
            }
            continue;
        };

        check_extension_digest_pins(ext_id, decl, manifest_uri, schema_uri, registry)?;

        apply_manifest_subschemas(doc, ext_id, manifest, registry)?;
    }

    Ok(())
}

fn apply_manifest_subschemas(
    doc: &Value,
    ext_id: &str,
    manifest: &HarnessExtensionManifest,
    registry: &ExtensionRegistry,
) -> Result<(), Error> {
    let Some(schemas) = &manifest.schemas else {
        return Ok(());
    };

    if let Some(composed_uri) = &schemas.composed_session_schema_uri
        && let Some(composed_schema) = registry.get_schema(composed_uri)
    {
        check_dynamic_anchor_ref_portability(composed_schema)?;
        let compiled = compile_schema(composed_schema, registry)?;
        validate_with_compiled(&compiled, doc)?;
    }

    if let Some(hstate_schema) = &schemas.harness_state {
        meta_validate_draft202012_offline(
            hstate_schema,
            &format!("/extensions/{ext_id}/harness_state"),
        )?;
        if let Some(state_val) = doc
            .get("harness_state")
            .and_then(Value::as_object)
            .and_then(|m| m.get(ext_id))
        {
            let validator = compile_schema(hstate_schema, registry)?;
            validator.validate(state_val).map_err(|err| {
                Error::validation(
                    "EXTENSION_HARNESS_STATE_INVALID",
                    format!("harness_state['{ext_id}'] failed manifest sub-schema: {err}"),
                )
                .with_path(format!("/harness_state/{ext_id}"))
            })?;
        }
    }

    if let Some(custom_schemas) = &schemas.custom_entries {
        for (ctype, subschema) in custom_schemas {
            meta_validate_draft202012_offline(
                subschema,
                &format!("/extensions/{ext_id}/custom_entries/{ctype}"),
            )?;
        }
        if let Some(Value::Array(entries)) = doc.get("entries") {
            for (idx, entry) in entries.iter().enumerate() {
                if entry.get("kind").and_then(Value::as_str) == Some("custom")
                    && let Some(ctype) = entry.get("custom_type").and_then(Value::as_str)
                    && let Some(subschema) = custom_schemas.get(ctype)
                {
                    let data = entry.get("data").ok_or_else(|| {
                        Error::validation(
                            "EXTENSION_CUSTOM_ENTRY_MISSING_DATA",
                            format!(
                                "custom entry '{ctype}' requires 'data' per manifest sub-schema"
                            ),
                        )
                        .with_path(format!("/entries/{idx}"))
                    })?;
                    let validator = compile_schema(subschema, registry)?;
                    validator.validate(data).map_err(|err| {
                        Error::validation(
                            "EXTENSION_CUSTOM_ENTRY_INVALID",
                            format!(
                                "custom entry '{ctype}' data failed manifest sub-schema: {err}"
                            ),
                        )
                        .with_path(format!("/entries/{idx}/data"))
                    })?;
                }
            }
        }
    }

    if let Some(opaque_schemas) = &schemas.opaque_blocks {
        for (ntype, subschema) in opaque_schemas {
            meta_validate_draft202012_offline(
                subschema,
                &format!("/extensions/{ext_id}/opaque_blocks/{ntype}"),
            )?;
        }
        if let Some(Value::Array(entries)) = doc.get("entries") {
            for (idx, entry) in entries.iter().enumerate() {
                let Some(Value::Array(blocks)) = entry.get("content") else {
                    continue;
                };
                for (bidx, block) in blocks.iter().enumerate() {
                    if block.get("type").and_then(Value::as_str) == Some("provider_opaque")
                        && block.get("provider").and_then(Value::as_str) == Some(ext_id)
                        && let Some(ntype) = block.get("native_type").and_then(Value::as_str)
                        && let Some(subschema) = opaque_schemas.get(ntype)
                    {
                        let payload = block.get("payload").unwrap_or(&Value::Null);
                        let validator = compile_schema(subschema, registry)?;
                        validator.validate(payload).map_err(|err| {
                            Error::validation(
                                "EXTENSION_OPAQUE_BLOCK_INVALID",
                                format!("provider_opaque block '{ext_id}/{ntype}' failed manifest sub-schema: {err}"),
                            )
                            .with_path(format!("/entries/{idx}/content/{bidx}/payload"))
                        })?;
                    }
                }
            }
        }
    }

    Ok(())
}

/// Validates a parsed session JSON value using Pass 1 (core schema + namespace rules)
/// followed by Pass 2 (offline `ExtensionRegistry` manifest sub-schema validation).
pub fn validate_session_value(
    doc: &Value,
    registry: &ExtensionRegistry,
    options: &SchemaValidateOptions,
    limits: &ResourceLimits,
) -> Result<(), Error> {
    check_json_limits(doc, limits)?;
    let core_schema = registry
        .get_schema(CANONICAL_SESSION_SCHEMA_ID)
        .ok_or_else(|| {
            Error::validation(
                "CORE_SCHEMA_MISSING",
                "core agent-session schema missing from registry",
            )
        })?;
    let validator = compile_schema(core_schema, registry)?;
    validate_with_compiled(&validator, doc)?;
    validate_document_namespaces(doc)?;
    run_two_pass_manifest_checks(doc, registry, options)?;
    Ok(())
}

/// Validates a parsed session JSON value against an explicit composed schema
/// overriding core `$dynamicAnchor` hooks after checking `$id#/$defs/...` URI portability.
pub fn validate_session_with_composed_schema(
    doc: &Value,
    composed_schema: &Value,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<(), Error> {
    check_json_limits(doc, limits)?;
    check_dynamic_anchor_ref_portability(composed_schema)?;
    let validator = compile_schema(composed_schema, registry)?;
    validate_with_compiled(&validator, doc)?;
    validate_document_namespaces(doc)?;
    Ok(())
}

/// Validates one parsed JSONL stream frame against `agent-session-stream.schema.json`
/// (or an explicit composed stream schema overriding `#extStreamHarnessState`), plus
/// optional two-pass manifest checks when active extensions are supplied.
pub fn validate_stream_frame_value(
    frame: &Value,
    composed_stream_schema: Option<&Value>,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<(), Error> {
    check_json_limits(frame, limits)?;
    let schema = match composed_stream_schema {
        Some(s) => {
            check_dynamic_anchor_ref_portability(s)?;
            s
        }
        None => registry
            .get_schema(CANONICAL_STREAM_SCHEMA_ID)
            .ok_or_else(|| {
                Error::validation(
                    "CORE_STREAM_SCHEMA_MISSING",
                    "core agent-session-stream schema missing from registry",
                )
            })?,
    };
    let validator = compile_schema(schema, registry)?;
    validate_with_compiled(&validator, frame)?;

    if frame.get("frame").and_then(Value::as_str) == Some("harness_state")
        && let (Some(harness), Some(state_val)) = (
            frame.get("harness").and_then(Value::as_str),
            frame.get("state"),
        )
        && let Some(manifest) = registry.get_manifest(harness)
        && let Some(hstate_schema) = manifest
            .schemas
            .as_ref()
            .and_then(|s| s.harness_state.as_ref())
    {
        meta_validate_draft202012_offline(hstate_schema, "/state")?;
        let sub_val = compile_schema(hstate_schema, registry)?;
        sub_val.validate(state_val).map_err(|err| {
            Error::validation(
                "EXTENSION_HARNESS_STATE_INVALID",
                format!("stream harness_state['{harness}'] failed manifest sub-schema: {err}"),
            )
            .with_path("/state")
        })?;
    }
    Ok(())
}

/// Validates a `HarnessExtensionManifest` JSON value against `agent-session-extension.schema.json`
/// and meta-validates every embedded Draft 2020-12 sub-schema.
pub fn validate_manifest_value(
    manifest_val: &Value,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<HarnessExtensionManifest, Error> {
    check_json_limits(manifest_val, limits)?;
    let ext_schema = registry
        .get_schema(CANONICAL_EXTENSION_SCHEMA_ID)
        .ok_or_else(|| {
            Error::validation(
                "EXTENSION_SCHEMA_MISSING",
                "core agent-session-extension schema missing from registry",
            )
        })?;
    let validator = compile_schema(ext_schema, registry)?;
    validate_with_compiled(&validator, manifest_val)?;

    let manifest: HarnessExtensionManifest =
        serde_json::from_value(manifest_val.clone()).map_err(|err| {
            Error::validation(
                "INVALID_MANIFEST_SHAPE",
                format!("manifest failed typed deserialization: {err}"),
            )
        })?;

    if let Some(schemas) = &manifest.schemas {
        if let Some(hs) = &schemas.harness_state {
            meta_validate_draft202012_offline(hs, "/schemas/harness_state")?;
        }
        if let Some(custom_map) = &schemas.custom_entries {
            for (k, s) in custom_map {
                meta_validate_draft202012_offline(s, &format!("/schemas/custom_entries/{k}"))?;
            }
        }
        if let Some(opaque_map) = &schemas.opaque_blocks {
            for (k, s) in opaque_map {
                meta_validate_draft202012_offline(s, &format!("/schemas/opaque_blocks/{k}"))?;
            }
        }
    }

    Ok(manifest)
}
