//! Sans-I/O Draft 2020-12 schema types, RFC 8785 canonicalizer, and offline validator
//! for the Agent Session canonical Intermediate Representation (`spec_version = "1.0.0"`).

#![forbid(unsafe_code)]

pub mod block;
pub mod canonical;
pub mod entry;
pub mod error;
pub mod extension;
pub mod harness_state;
pub mod limits;
pub mod names;
pub mod registry;
pub mod stream;
pub mod types;
pub mod validate;

pub use block::*;
pub use canonical::{sha256_canonical_json, sha256_hex, to_canonical_json};
pub use entry::*;
pub use error::{Error, ErrorKind};
pub use extension::*;
pub use harness_state::*;
pub use limits::{
    DEFAULT_MAX_ARRAY_LENGTH, DEFAULT_MAX_DECOMPRESSED_BYTES, DEFAULT_MAX_FRAME_BYTES,
    DEFAULT_MAX_NESTING_DEPTH, ResourceLimits, check_json_limits,
};
pub use names::*;
pub use registry::{
    CORE_EXTENSION_SCHEMA_JSON, CORE_SESSION_SCHEMA_JSON, CORE_STREAM_SCHEMA_JSON,
    ExtensionRegistry, OfflineSchemaRetriever,
};
pub use stream::{HeaderFrame, StreamFrame};
pub use types::*;
pub use validate::{
    SchemaValidateOptions, check_dynamic_anchor_ref_portability, meta_validate_draft202012_offline,
    validate_manifest_value, validate_session_value, validate_session_with_composed_schema,
    validate_stream_frame_value,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const EXAMPLE_SESSIONS: &[(&str, &str)] = &[
        (
            "agy",
            include_str!("../../../../examples/agy.agent-session.json"),
        ),
        (
            "claude-code",
            include_str!("../../../../examples/claude-code.agent-session.json"),
        ),
        (
            "codex",
            include_str!("../../../../examples/codex.agent-session.json"),
        ),
        (
            "kilo",
            include_str!("../../../../examples/kilo.agent-session.json"),
        ),
        (
            "multi-harness-sync",
            include_str!("../../../../examples/multi-harness-sync.agent-session.json"),
        ),
        (
            "pi",
            include_str!("../../../../examples/pi.agent-session.json"),
        ),
        (
            "strix",
            include_str!("../../../../examples/strix.agent-session.json"),
        ),
        (
            "t3code",
            include_str!("../../../../examples/t3code.agent-session.json"),
        ),
    ];

    const EXAMPLE_CORE_STREAM: &str =
        include_str!("../../../../examples/session-stream.agent-session.jsonl");
    const X_CURSOR_EXT: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session-ext.json");
    const X_CURSOR_SESSION: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session.json");
    const X_CURSOR_SCHEMA: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session.schema.json");
    const X_CURSOR_STREAM_SCHEMA: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session-stream.schema.json");
    const X_CURSOR_STREAM_JSONL: &str =
        include_str!("../../../../examples/extensions/x-cursor-stream.agent-session.jsonl");

    #[test]
    fn validates_and_round_trips_all_builtin_example_sessions() {
        let registry = ExtensionRegistry::new();
        let limits = ResourceLimits::new();
        let opts = SchemaValidateOptions::strict();

        for (name, raw) in EXAMPLE_SESSIONS {
            let value: Value = serde_json::from_str(raw).unwrap();
            validate_session_value(&value, &registry, &opts, &limits)
                .unwrap_or_else(|e| panic!("example '{name}' failed schema validation: {e}"));

            let typed: AgentSession = serde_json::from_value(value.clone())
                .unwrap_or_else(|e| panic!("example '{name}' failed typed deserialize: {e}"));
            let reserialized = serde_json::to_value(&typed)
                .unwrap_or_else(|e| panic!("example '{name}' failed re-serialize: {e}"));
            validate_session_value(&reserialized, &registry, &opts, &limits)
                .unwrap_or_else(|e| panic!("reserialized '{name}' failed schema validation: {e}"));
        }
    }

    #[test]
    fn validates_and_round_trips_core_stream_jsonl() {
        let registry = ExtensionRegistry::new();
        let limits = ResourceLimits::new();

        for (idx, line) in EXAMPLE_CORE_STREAM.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let val: Value = serde_json::from_str(line).unwrap();
            validate_stream_frame_value(&val, None, &registry, &limits)
                .unwrap_or_else(|e| panic!("stream line {} failed: {e}", idx + 1));
            let frame: StreamFrame = serde_json::from_value(val).unwrap();
            let round = serde_json::to_value(&frame).unwrap();
            validate_stream_frame_value(&round, None, &registry, &limits).unwrap();
        }
    }

    #[test]
    fn validates_x_cursor_composed_two_pass_and_stream() {
        let mut registry = ExtensionRegistry::new();
        let limits = ResourceLimits::new();

        let ext_val: Value = serde_json::from_str(X_CURSOR_EXT).unwrap();
        let manifest = validate_manifest_value(&ext_val, &registry, &limits).unwrap();
        assert_eq!(manifest.harness_id.as_str(), "x-cursor");
        registry
            .register_manifest(Some("./x-cursor.agent-session-ext.json"), manifest)
            .unwrap();

        let composed_session_schema = registry
            .register_schema_str(
                "https://example.com/agent-session/extensions/x-cursor.agent-session.schema.json",
                X_CURSOR_SCHEMA,
                None,
            )
            .unwrap();
        let composed_stream_schema = registry
            .register_schema_str(
                "https://example.com/agent-session/extensions/x-cursor.agent-session-stream.schema.json",
                X_CURSOR_STREAM_SCHEMA,
                None,
            )
            .unwrap();

        let session_val: Value = serde_json::from_str(X_CURSOR_SESSION).unwrap();
        validate_session_with_composed_schema(
            &session_val,
            &composed_session_schema,
            &registry,
            &limits,
        )
        .unwrap();
        validate_session_value(
            &session_val,
            &registry,
            &SchemaValidateOptions::strict(),
            &limits,
        )
        .unwrap();

        let typed: AgentSession = serde_json::from_value(session_val).unwrap();
        assert!(
            typed
                .harness_state
                .as_ref()
                .unwrap()
                .extensions
                .contains_key("x-cursor")
        );

        for line in X_CURSOR_STREAM_JSONL.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let frame_val: Value = serde_json::from_str(line).unwrap();
            validate_stream_frame_value(
                &frame_val,
                Some(&composed_stream_schema),
                &registry,
                &limits,
            )
            .unwrap();
            validate_stream_frame_value(&frame_val, None, &registry, &limits).unwrap();
        }
    }

    #[test]
    fn two_pass_rejects_bad_x_cursor_state_against_core_schema() {
        let mut registry = ExtensionRegistry::new();
        let limits = ResourceLimits::new();
        registry
            .register_manifest_str(
                Some("./x-cursor.agent-session-ext.json"),
                X_CURSOR_EXT,
                None,
            )
            .unwrap();
        registry
            .register_schema_str(
                "https://example.com/agent-session/extensions/x-cursor.agent-session.schema.json",
                X_CURSOR_SCHEMA,
                None,
            )
            .unwrap();

        let mut bad_doc: Value = serde_json::from_str(X_CURSOR_SESSION).unwrap();
        bad_doc["harness_state"]["x-cursor"] = json!({ "unexpected": 1 });

        let err = validate_session_value(
            &bad_doc,
            &registry,
            &SchemaValidateOptions::strict(),
            &limits,
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ValidationError);
        assert_eq!(err.exit_code(), 2);
    }

    #[test]
    fn rejects_unnamespaced_extension_and_implicit_network_fetch_and_bad_digest() {
        assert!(ExtensionHarnessName::parse("cursor").is_err());
        assert!(ExtensionHarnessName::parse("x-cursor").is_ok());
        assert!(ExtensionHarnessName::parse("com.acme:helper").is_ok());
        assert!(CanonicalToolName::parse("cursor:apply").is_err());
        assert!(CanonicalToolName::parse("x-cursor:composer_apply").is_ok());
        assert!(DegradationCode::parse("BAD_CODE").is_err());
        assert!(DegradationCode::parse("X_CURSOR_NOTEPAD_OMITTED").is_ok());

        let registry = ExtensionRegistry::new();
        let limits = ResourceLimits::new();
        let bad_remote_schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/bad.schema.json",
            "$ref": "https://evil.invalid/remote.json"
        });
        let doc: Value = serde_json::from_str(EXAMPLE_SESSIONS[0].1).unwrap();
        let err =
            validate_session_with_composed_schema(&doc, &bad_remote_schema, &registry, &limits)
                .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ValidationError);

        let mut reg_pin = ExtensionRegistry::new();
        let err_pin = reg_pin
            .register_manifest_str(
                Some("./x-cursor.agent-session-ext.json"),
                X_CURSOR_EXT,
                Some("0000000000000000000000000000000000000000000000000000000000000000"),
            )
            .unwrap_err();
        assert_eq!(err_pin.kind, ErrorKind::IntegrityMismatchError);
        assert_eq!(err_pin.exit_code(), 3);
    }

    #[test]
    fn enforces_required_extension_relative_dynamic_ref_and_resource_limits() {
        let mut registry = ExtensionRegistry::new();
        registry
            .register_schema_str(
                "https://example.com/agent-session/extensions/x-cursor.agent-session.schema.json",
                X_CURSOR_SCHEMA,
                None,
            )
            .unwrap();
        let limits = ResourceLimits::new();
        let mut doc: Value = serde_json::from_str(X_CURSOR_SESSION).unwrap();
        doc["extensions"]["x-cursor"]["required"] = json!(true);

        let err_req =
            validate_session_value(&doc, &registry, &SchemaValidateOptions::strict(), &limits)
                .unwrap_err();
        assert_eq!(err_req.kind, ErrorKind::RequiredExtensionRefusal);
        assert_eq!(err_req.exit_code(), 3);

        let relative_anchor_schema = json!({
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "$id": "https://example.com/bad-anchor.schema.json",
            "$ref": CANONICAL_SESSION_SCHEMA_ID,
            "$defs": {
                "Foo": { "type": "object" },
                "ExtHarnessStateMap": {
                    "$dynamicAnchor": "extHarnessStateMap",
                    "properties": { "x-foo": { "$ref": "#/$defs/Foo" } }
                }
            }
        });
        let err_rel = check_dynamic_anchor_ref_portability(&relative_anchor_schema).unwrap_err();
        assert_eq!(err_rel.code, "RELATIVE_DYNAMIC_ANCHOR_REF");

        let mut deep = json!(0);
        for _ in 0..505 {
            deep = json!([deep]);
        }
        let err_depth = check_json_limits(&deep, &limits).unwrap_err();
        assert_eq!(err_depth.kind, ErrorKind::ResourceLimitExceeded);
        assert_eq!(err_depth.exit_code(), 3);

        let wide = json!(vec![0u8; DEFAULT_MAX_ARRAY_LENGTH + 1]);
        let err_arr = check_json_limits(&wide, &limits).unwrap_err();
        assert_eq!(err_arr.kind, ErrorKind::ResourceLimitExceeded);

        let mut canonical_probe = json!({ "z": 1.0, "\u{1f600}": -0.0, "a": 2 });
        let jcs = to_canonical_json(&canonical_probe).unwrap();
        assert_eq!(jcs, r#"{"a":2,"z":1,"😀":0}"#);
        canonical_probe["num"] = json!(0.1 + 0.2);
        assert!(sha256_canonical_json(&canonical_probe).unwrap().len() == 64);
    }
}
