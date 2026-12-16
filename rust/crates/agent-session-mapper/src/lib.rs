//! Sans-I/O declarative crosswalk mapping (`ExaDev/crossmap`), three-valued predicate filtering
//! (`ExaDev/trilean`), custom codec hooks, and offline `HarnessExtensionManifest` execution.

#![forbid(unsafe_code)]

pub mod codec;
pub mod convert;
pub mod mapper;
pub mod predicate;

pub use codec::{
    Base64Utf8Codec, CodecHook, Rfc3339NormalizeCodec, ToolAliasCodec, build_codec_registry,
};
pub use convert::{serde_to_shape, shape_to_serde};
pub use mapper::{
    CompiledCrosswalkSpec, DeclarativeMapper, apply_entry_residue_to_origin,
    enforce_required_extensions, extract_entry_residue_from_origin,
};
pub use predicate::PredicateFilter;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session_schema::{
        AgentSession, CanonicalToolName, DeclarativeMappingScope, ErrorKind, ExtensionDeclaration,
        ExtensionHarnessName, HarnessExtensionManifest, ResourceLimits,
    };
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use trilean_eval::evaluate::Evaluation;

    const X_CURSOR_MANIFEST: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session-ext.json");
    const X_CURSOR_SESSION: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session.json");
    const CLAUDE_SESSION: &str =
        include_str!("../../../../examples/claude-code.agent-session.json");

    #[test]
    fn x_cursor_crosswalk_exercises_residue_union_recurse_codec_and_trilean_when_round_trip() {
        let mut mapper = DeclarativeMapper::new();
        let manifest: HarnessExtensionManifest = serde_json::from_str(X_CURSOR_MANIFEST).unwrap();
        let spec_uri = manifest
            .declarative_mappings
            .as_ref()
            .and_then(|m| m.first())
            .and_then(|m| m.spec_uri.clone())
            .unwrap();

        // Crosswalk combining residue, union (cases + decodeWhen/encodeWhen), recurse, codec (tool_alias:x-cursor),
        // and trilean pathMatches/anyMatch when predicates.
        let crosswalk_json = json!({
            "source": "x-cursor-native",
            "target": "agent-session-ir",
            "keep": ["tags", "file_path"],
            "defs": {
                "ContextNode": {
                    "rules": [
                        { "op": "move", "from": "label", "to": "title" },
                        { "op": "recurse", "from": "children[]", "to": "subnodes[]", "def": "ContextNode" }
                    ]
                }
            },
            "rules": [
                { "op": "move", "from": "bubbleId", "to": "id" },
                {
                    "op": "codec",
                    "from": "rawTool",
                    "to": "canonicalTool",
                    "codec": "tool_alias:x-cursor",
                    "when": {
                        "kind": "allOf",
                        "operands": [
                            {
                                "kind": "textCompare",
                                "op": "pathMatches",
                                "left": { "kind": "reference", "key": "file_path" },
                                "right": { "kind": "textLiteral", "value": "src/**" }
                            },
                            {
                                "kind": "anyMatch",
                                "operand": { "kind": "reference", "key": "tags" },
                                "item": {
                                    "kind": "textCompare",
                                    "op": "equals",
                                    "left": { "kind": "item" },
                                    "right": { "kind": "textLiteral", "value": "composer" }
                                }
                            }
                        ]
                    }
                },
                {
                    "op": "union",
                    "from": "events[]",
                    "to": "normalized_events[]",
                    "cases": [
                        {
                            "encodeWhen": {
                                "kind": "textCompare",
                                "op": "equals",
                                "left": { "kind": "reference", "key": "kind" },
                                "right": { "kind": "textLiteral", "value": "checkpoint" }
                            },
                            "decodeWhen": {
                                "kind": "textCompare",
                                "op": "equals",
                                "left": { "kind": "reference", "key": "entry_type" },
                                "right": { "kind": "textLiteral", "value": "custom" }
                            },
                            "rules": [
                                { "op": "move", "from": "checkpointId", "to": "cid" }
                            ],
                            "oneWay": [
                                { "op": "default", "to": "entry_type", "value": "custom", "direction": "encode" },
                                { "op": "default", "to": "kind", "value": "checkpoint", "direction": "decode" }
                            ]
                        },
                        {
                            "encodeWhen": {
                                "kind": "textCompare",
                                "op": "equals",
                                "left": { "kind": "reference", "key": "kind" },
                                "right": { "kind": "textLiteral", "value": "note" }
                            },
                            "decodeWhen": {
                                "kind": "textCompare",
                                "op": "equals",
                                "left": { "kind": "reference", "key": "entry_type" },
                                "right": { "kind": "textLiteral", "value": "annotation" }
                            },
                            "rules": [
                                { "op": "move", "from": "body", "to": "text" }
                            ],
                            "oneWay": [
                                { "op": "default", "to": "entry_type", "value": "annotation", "direction": "encode" },
                                { "op": "default", "to": "kind", "value": "note", "direction": "decode" }
                            ]
                        }
                    ]
                },
                { "op": "recurse", "from": "contextTree", "to": "context", "def": "ContextNode" },
                { "op": "residue", "to": "origin_extra_fields" }
            ]
        });

        mapper.stage_spec(&spec_uri, crosswalk_json).unwrap();
        mapper.register_manifest(manifest).unwrap();

        let native_doc = json!({
            "bubbleId": "bubble-99",
            "file_path": "src/lib/router.ts",
            "tags": ["editor", "composer"],
            "rawTool": "composer_apply",
            "events": [
                { "kind": "checkpoint", "checkpointId": "cp-1" },
                { "kind": "note", "body": "applied cleanly" }
            ],
            "contextTree": {
                "label": "workspace",
                "children": [
                    { "label": "src" },
                    { "label": "tests", "children": [{ "label": "unit.test.ts" }] }
                ]
            },
            "cursorTabId": 42,
            "isAgentic": true
        });

        let ir_doc = mapper
            .map_native_to_ir("x-cursor", DeclarativeMappingScope::Entry, &native_doc)
            .unwrap();
        assert_eq!(ir_doc["id"], "bubble-99");
        assert_eq!(ir_doc["canonicalTool"], "x-cursor:composer_apply");
        assert_eq!(ir_doc["normalized_events"][0]["entry_type"], "custom");
        assert_eq!(ir_doc["normalized_events"][0]["cid"], "cp-1");
        assert_eq!(
            ir_doc["context"]["subnodes"][1]["subnodes"][0]["title"],
            "unit.test.ts"
        );
        assert_eq!(ir_doc["origin_extra_fields"]["cursorTabId"], 42);
        assert_eq!(ir_doc["origin_extra_fields"]["isAgentic"], true);

        let round_tripped = mapper
            .map_ir_to_native("x-cursor", DeclarativeMappingScope::Entry, &ir_doc)
            .unwrap();
        assert_eq!(round_tripped, native_doc);

        assert_eq!(
            mapper.resolve_tool_to_canonical("x-cursor", "run_terminal_cmd"),
            Some(CanonicalToolName::parse("shell").unwrap())
        );
        assert_eq!(
            mapper.resolve_tool_to_native("x-cursor", "x-cursor:composer_apply"),
            Some("composer_apply".to_owned())
        );
    }

    #[test]
    fn rejects_unstaged_spec_uri_offline_and_enforces_required_extensions() {
        let mut mapper = DeclarativeMapper::new();
        let manifest: HarnessExtensionManifest = serde_json::from_str(X_CURSOR_MANIFEST).unwrap();
        let err = mapper.register_manifest(manifest).unwrap_err();
        assert_eq!(err.kind, ErrorKind::ValidationError);
        assert_eq!(err.code, "UNSTAGED_MAPPING_SPEC_URI");

        // Unregistered optional extension succeeds while required=true triggers refusal.
        let session: AgentSession = serde_json::from_str(X_CURSOR_SESSION).unwrap();
        let opt_list = enforce_required_extensions(&session, &mapper, None, false).unwrap();
        assert_eq!(opt_list, vec!["x-cursor".to_owned()]);

        let mut req_session = session.clone();
        if let Some(exts) = req_session.extensions.as_mut()
            && let Some(decl) = exts.get_mut(&ExtensionHarnessName::parse("x-cursor").unwrap())
        {
            decl.required = Some(true);
        }
        let err = enforce_required_extensions(&req_session, &mapper, None, false).unwrap_err();
        assert_eq!(err.kind, ErrorKind::RequiredExtensionRefusal);
        assert_eq!(err.code, "REQUIRED_EXTENSION_UNREGISTERED");

        // Explicit lossy override allows proceeding with required unregistered extension.
        let skipped = enforce_required_extensions(&req_session, &mapper, None, true).unwrap();
        assert_eq!(skipped, vec!["x-cursor".to_owned()]);

        // Registering an optional unknown extension succeeds cleanly without override.
        let mut opt_session = session.clone();
        let mut exts = BTreeMap::new();
        exts.insert(
            ExtensionHarnessName::parse("x-optional").unwrap(),
            ExtensionDeclaration {
                version: "1.0.0".to_owned(),
                schema: None,
                manifest: None,
                required: Some(false),
                description: None,
                config: None,
            },
        );
        opt_session.extensions = Some(exts);
        let optional = enforce_required_extensions(&opt_session, &mapper, None, false).unwrap();
        assert_eq!(optional, vec!["x-optional".to_owned()]);
    }

    #[test]
    fn trilean_predicate_filter_handles_path_matches_starts_with_and_indeterminate() {
        let limits = ResourceLimits::default();
        let session: AgentSession = serde_json::from_str(CLAUDE_SESSION).unwrap();

        let pred_json = json!({
            "kind": "allOf",
            "operands": [
                {
                    "kind": "textCompare",
                    "op": "pathMatches",
                    "left": { "kind": "reference", "key": "origin.harness" },
                    "right": { "kind": "textLiteral", "value": "claude*" }
                },
                {
                    "kind": "textCompare",
                    "op": "startsWith",
                    "left": { "kind": "reference", "key": "stream_id" },
                    "right": { "kind": "textLiteral", "value": "main" }
                }
            ]
        });
        let filter = PredicateFilter::parse(&pred_json, &limits).unwrap();
        let first = filter.evaluate_entry(&session.entries[0], &limits).unwrap();
        assert!(matches!(first, Evaluation::Definite(true)));

        // Missing referenced key yields Indeterminate cleanly.
        let missing_pred = PredicateFilter::parse(
            &json!({
                "kind": "textCompare",
                "op": "equals",
                "left": { "kind": "reference", "key": "nonexistent.field" },
                "right": { "kind": "textLiteral", "value": "x" }
            }),
            &limits,
        )
        .unwrap();
        let res = missing_pred
            .evaluate_entry(&session.entries[0], &limits)
            .unwrap();
        assert!(matches!(res, Evaluation::Indeterminate(_)));

        // Origin extra_fields round-trip helper preserves residue.
        let mut origin = session.entries[0].base().origin.clone();
        let residue = json!({ "rawTag": "abc", "count": 3 });
        apply_entry_residue_to_origin(&mut origin, &residue).unwrap();
        let extracted: Value = extract_entry_residue_from_origin(&origin);
        assert_eq!(extracted, residue);
    }

    #[test]
    fn custom_codec_hook_and_builtin_codecs_round_trip() {
        #[derive(Debug)]
        struct TagHook;
        impl CodecHook for TagHook {
            fn name(&self) -> &str {
                "tag_wrap"
            }
            fn encode(
                &self,
                value: &Value,
                _params: Option<&Value>,
                _limits: &ResourceLimits,
            ) -> Result<Value, agent_session_schema::Error> {
                let s = value.as_str().unwrap();
                Ok(Value::String(format!("wrapped:{s}")))
            }
            fn decode(
                &self,
                value: &Value,
                _params: Option<&Value>,
                _limits: &ResourceLimits,
            ) -> Result<Value, agent_session_schema::Error> {
                let s = value.as_str().unwrap();
                Ok(Value::String(
                    s.strip_prefix("wrapped:").unwrap_or(s).to_owned(),
                ))
            }
        }

        let mut mapper = DeclarativeMapper::new();
        mapper.register_custom_codec(TagHook);
        mapper
            .stage_spec(
                "local://custom-hook",
                json!({
                    "source": "native",
                    "target": "ir",
                    "rules": [
                        { "op": "codec", "from": "msg", "to": "text", "codec": "tag_wrap" },
                        { "op": "codec", "from": "raw", "to": "b64", "codec": "base64_utf8" },
                        { "op": "codec", "from": "ts", "to": "timestamp", "codec": "rfc3339_normalize" }
                    ]
                }),
            )
            .unwrap();

        let mut manifest: HarnessExtensionManifest =
            serde_json::from_str(X_CURSOR_MANIFEST).unwrap();
        manifest.harness_id = ExtensionHarnessName::parse("x-custom-hook").unwrap();
        manifest.schemas = None;
        manifest.declarative_mappings =
            Some(vec![agent_session_schema::ExtensionDeclarativeMapping {
                engine: agent_session_schema::DeclarativeMappingEngine::Crossmap,
                direction: agent_session_schema::DeclarativeMappingDirection::Bidirectional,
                scope: DeclarativeMappingScope::Session,
                spec_uri: Some("local://custom-hook".to_owned()),
                spec_inline: None,
                notes: None,
            }]);
        mapper.register_manifest(manifest).unwrap();

        let input = json!({
            "msg": "hello",
            "raw": "utf8 payload",
            "ts": "2026-12-16T09:00:00Z"
        });
        let encoded = mapper
            .map_native_to_ir("x-custom-hook", DeclarativeMappingScope::Session, &input)
            .unwrap();
        assert_eq!(encoded["text"], "wrapped:hello");
        assert_eq!(encoded["b64"], "dXRmOCBwYXlsb2Fk");
        let decoded = mapper
            .map_ir_to_native("x-custom-hook", DeclarativeMappingScope::Session, &encoded)
            .unwrap();
        assert_eq!(decoded, input);
    }
}
