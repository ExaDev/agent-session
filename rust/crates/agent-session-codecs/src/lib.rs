//! Sans-I/O memory-to-IR and IR-to-memory codecs, complete 7-harness tool table
//! (`SPEC.md` Section 5.1), offline extension dispatch, and lossless hub tunneling.

#![forbid(unsafe_code)]

pub mod claude_code;
pub mod codex;
pub mod extension;
pub mod pi;
pub mod tools;
pub mod types;

pub use claude_code::{decode_claude_code, encode_claude_code};
pub use codex::{decode_codex, encode_codex};
pub use extension::{
    decode_extension_record, encode_extension_record, verify_session_extension_requirements,
};
pub use pi::{decode_pi, encode_pi};
pub use tools::{
    all_builtin_primitive_tools, builtin_canonical_to_native, builtin_native_to_canonical,
    canonical_tool_to_native, native_tool_to_canonical,
};
pub use types::{
    ClaudeCodeNativeBundle, ClaudeSubagentTranscript, CodecDecodeOutput, CodecEncodeOutput,
    CodexNativeBundle, CodexSubagentRollout, PiNativeBundle, extract_tunneled_session_for,
    parse_jsonl_lines,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session_core::{LowerOptions, TunnelPolicy};
    use agent_session_schema::{
        BuiltinCanonicalTool, BuiltinHarness, ExtensionRegistry, FidelityMode, HarnessName,
        ResourceLimits, SessionEntry,
    };
    use serde_json::{Map, json};

    #[test]
    fn tool_matrix_covers_all_7_harnesses_and_all_12_primitives() {
        let harnesses = [
            BuiltinHarness::Codex,
            BuiltinHarness::ClaudeCode,
            BuiltinHarness::Agy,
            BuiltinHarness::Pi,
            BuiltinHarness::Kilo,
            BuiltinHarness::Strix,
            BuiltinHarness::T3Code,
        ];
        for h in harnesses {
            for &prim in all_builtin_primitive_tools() {
                let native = builtin_canonical_to_native(h, prim).unwrap();
                assert!(!native.is_empty());
                assert!(builtin_native_to_canonical(h, native).is_some());
            }
        }
        assert_eq!(
            builtin_canonical_to_native(BuiltinHarness::Agy, BuiltinCanonicalTool::EditFile),
            Some("replace_file_content")
        );
        assert_eq!(
            builtin_canonical_to_native(BuiltinHarness::Strix, BuiltinCanonicalTool::SpawnAgent),
            Some("create_agent")
        );
        assert_eq!(
            builtin_canonical_to_native(BuiltinHarness::Kilo, BuiltinCanonicalTool::SpawnAgent),
            Some("task")
        );
    }

    #[test]
    fn codex_round_trip_preserves_ui_mirrors_raw_bytes_and_incomplete_tail() {
        let raw_complete = concat!(
            r#"{"timestamp":"2026-10-01T14:22:10Z","ordinal":0,"type":"session_meta","payload":{"session_id":"t-1","cwd":"/workspace/app","cli_version":"0.159.2","originator":"codex_cli_rs","base_instructions":{"text":"Assistant."},"dynamic_tools":[{"name":"exec_command"}]}}"#,
            "\n",
            r#"{"timestamp":"2026-10-01T14:22:12Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Fix bug"}]}}"#,
            "\n",
            r#"{"timestamp":"2026-10-01T14:22:12Z","ordinal":2,"type":"event_msg","payload":{"type":"user_message","message":"Fix bug"}}"#,
            "\n",
            r#"{"timestamp":"2026-10-01T14:22:15Z","ordinal":3,"type":"response_item","payload":{"type":"function_call","call_id":"c1","name":"apply_patch","arguments":"{\"patch\":\"x\"}"}}"#,
            "\n",
            r#"{"timestamp":"2026-10-01T14:22:16Z","ordinal":4,"type":"response_item","payload":{"type":"function_call_output","call_id":"c1","output":"ok"}}"#,
            "\n",
            r#"{"timestamp":"2026-10-01T14:22:17Z","ordinal":5,"type":"token_usage_record","payload":{"last_token_usage":{"input_tokens":100,"output_tokens":20,"total_tokens":120}}}"#,
            "\n"
        );
        let with_partial = format!("{raw_complete}{{\"timestamp\":\"2026-10-01T14:22:18Z\"");
        let limits = ResourceLimits::default();
        let registry = ExtensionRegistry::new();

        let decoded = decode_codex(
            &CodexNativeBundle {
                rollout_jsonl: with_partial,
                compressed_zst: true,
                rollout_id: Some("t-1".to_owned()),
                ..Default::default()
            },
            &limits,
        )
        .unwrap();

        assert!(decoded.incomplete_tail.is_some());
        assert_eq!(
            decoded.incomplete_tail.unwrap().offset,
            raw_complete.len() as u64
        );
        assert!(
            decoded.session.entries[2]
                .base()
                .annotations
                .as_ref()
                .unwrap()
                .get("codex_ui_mirror")
                == Some(&json!(true))
        );

        let encoded = encode_codex(
            &decoded.session,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Codex)),
            &registry,
            &limits,
        )
        .unwrap();
        assert!(encoded.fidelity_report.lossless);
        assert_eq!(
            encoded.fidelity_report.mode,
            Some(FidelityMode::SameHarness)
        );
        assert_eq!(encoded.native.rollout_jsonl, raw_complete);
        assert!(encoded.native.compressed_zst);
    }

    #[test]
    fn claude_round_trip_dedupes_fragments_and_pi_tunnels_losslessly() {
        let cc_jsonl = concat!(
            r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-10-05T09:10:00Z","sessionId":"cc-1","cwd":"/repo","message":{"role":"user","content":[{"type":"text","text":"Check auth"}]}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-10-05T09:10:01Z","sessionId":"cc-1","message":{"id":"msg_1","model":"claude-opus-4-8","role":"assistant","content":[{"type":"thinking","thinking":"Tracing...","signature":"sig_abc"}]}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"a2","parentUuid":"a1","timestamp":"2026-10-05T09:10:02Z","sessionId":"cc-1","message":{"id":"msg_1","model":"claude-opus-4-8","role":"assistant","stop_reason":"tool_use","content":[{"type":"tool_use","id":"t1","name":"Edit","input":{"file_path":"a.rs"}}]}}"#,
            "\n",
            r#"{"type":"system","subtype":"compact_boundary","uuid":"cb1","parentUuid":null,"logicalParentUuid":"a2","timestamp":"2026-10-05T09:10:05Z","sessionId":"cc-1","content":"compacted","compactMetadata":{"trigger":"auto","preTokens":12000}}"#,
            "\n"
        );
        let mut sub_meta = Map::new();
        sub_meta.insert("agentType".to_owned(), json!("Explore"));
        sub_meta.insert("spawnDepth".to_owned(), json!(1));
        let sub_jsonl = concat!(
            r#"{"type":"assistant","uuid":"sa1","parentUuid":null,"timestamp":"2026-10-05T09:10:03Z","sessionId":"cc-1","message":{"id":"msg_sub","role":"assistant","content":[{"type":"text","text":"Done exploring"}]}}"#,
            "\n"
        );

        let limits = ResourceLimits::default();
        let registry = ExtensionRegistry::new();
        let decoded_cc = decode_claude_code(
            &ClaudeCodeNativeBundle {
                main_jsonl: cc_jsonl.to_owned(),
                identity_id: Some("work-profile".to_owned()),
                subagents: vec![ClaudeSubagentTranscript {
                    agent_id: "sub-explore".to_owned(),
                    jsonl: sub_jsonl.to_owned(),
                    meta: Some(sub_meta),
                    spawned_by_entry_id: Some("a2".to_owned()),
                    spawned_by_tool_call_id: Some("t1".to_owned()),
                }],
                ..Default::default()
            },
            &limits,
        )
        .unwrap();

        // Streaming fragments msg_1 collapsed in IR (u1, a1/a2 merged, cb1 + subagent sa1 = 4 entries).
        assert_eq!(decoded_cc.session.entries.len(), 4);
        assert_eq!(
            decoded_cc
                .session
                .harness_state
                .as_ref()
                .unwrap()
                .claude_code
                .as_ref()
                .unwrap()
                .raw_line_archive
                .as_ref()
                .unwrap()
                .len(),
            4
        );
        assert_eq!(
            decoded_cc
                .session
                .session
                .origin
                .raw_metadata
                .as_ref()
                .unwrap()
                .get("identity_id"),
            Some(&json!("work-profile"))
        );

        // Same-harness round-trip recovers pre-dedupe exact bytes.
        let re_encoded_cc = encode_claude_code(
            &decoded_cc.session,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::ClaudeCode)),
            &registry,
            &limits,
        )
        .unwrap();
        assert_eq!(re_encoded_cc.native.main_jsonl, cc_jsonl);
        assert_eq!(re_encoded_cc.native.subagents[0].jsonl, sub_jsonl);

        // Cross-harness hub tunneling: Claude Code -> Pi Hub -> Claude Code with zero byte loss!
        let mut to_pi = LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Pi));
        to_pi.tunnel_policy = TunnelPolicy::Force;
        let encoded_pi_hub = encode_pi(&decoded_cc.session, &to_pi, &registry, &limits).unwrap();
        assert!(encoded_pi_hub.fidelity_report.lossless);
        assert_eq!(
            encoded_pi_hub.fidelity_report.mode,
            Some(FidelityMode::Tunneled)
        );

        let decoded_pi_hub = decode_pi(&encoded_pi_hub.native, &limits).unwrap();
        let recovered_cc = encode_claude_code(
            &decoded_pi_hub.session,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::ClaudeCode)),
            &registry,
            &limits,
        )
        .unwrap();
        assert!(recovered_cc.fidelity_report.lossless);
        assert_eq!(
            recovered_cc.fidelity_report.mode,
            Some(FidelityMode::Tunneled)
        );
        assert_eq!(recovered_cc.native.main_jsonl, cc_jsonl);
    }

    #[test]
    fn pi_v3_multi_root_and_context_edit_round_trips_byte_exact() {
        let pi_jsonl = concat!(
            r#"{"type":"session","version":3,"id":"pi-99","timestamp":"2026-12-03T14:00:00.000Z","cwd":"/proj"}"#,
            "\n",
            r#"{"type":"message","id":"m0","parentId":null,"timestamp":"2026-12-03T14:00:01.000Z","message":{"role":"user","content":[{"type":"text","text":"Root A"}]}}"#,
            "\n",
            r#"{"type":"message","id":"m1","parentId":"m0","timestamp":"2026-12-03T14:00:02.000Z","message":{"role":"assistant","provider":"openai","model":"gpt-4o","content":[{"type":"text","text":"Reply A"}]}}"#,
            "\n",
            r#"{"type":"context_edit","id":"ce1","parentId":"m1","timestamp":"2026-12-03T14:00:03.000Z","targetEntryId":"m0","operation":"replace","replacementContent":"Revised Root A"}"#,
            "\n",
            r#"{"type":"custom","id":"cu1","parentId":null,"timestamp":"2026-12-03T14:00:04.000Z","customType":"x-notes.pin","participatesInContext":false,"data":{"pinned":true}}"#,
            "\n"
        );
        let limits = ResourceLimits::default();
        let registry = ExtensionRegistry::new();
        let decoded = decode_pi(
            &PiNativeBundle {
                main_jsonl: pi_jsonl.to_owned(),
                ..Default::default()
            },
            &limits,
        )
        .unwrap();

        let pi_state = decoded
            .session
            .harness_state
            .as_ref()
            .unwrap()
            .pi
            .as_ref()
            .unwrap();
        assert_eq!(pi_state.header_version, Some(3));
        assert_eq!(
            pi_state.root_entry_ids,
            Some(vec!["m0".to_owned(), "cu1".to_owned()])
        );
        assert!(matches!(
            decoded.session.entries[2],
            SessionEntry::ContextEdit(_)
        ));

        let encoded = encode_pi(
            &decoded.session,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Pi)),
            &registry,
            &limits,
        )
        .unwrap();
        assert!(encoded.fidelity_report.lossless);
        assert_eq!(encoded.native.main_jsonl, pi_jsonl);
    }
}
