//! Sans-I/O memory-to-IR and IR-to-memory codecs, complete 7-harness tool table
//! (`SPEC.md` Section 5.1), offline extension dispatch, and lossless hub tunneling.

#![forbid(unsafe_code)]

pub mod agy;
pub mod claude_code;
pub mod codex;
pub mod dispatch;
pub mod extension;
pub mod kilo;
pub mod pi;
pub mod proto_wire;
pub mod strix;
pub mod t3code;
pub mod tools;
pub mod types;

pub use agy::{
    AgyBrainArtifact, AgyIndexedBlob, AgyNativeBundle, AgyStepRecord, decode_agy, encode_agy,
};
pub use claude_code::{decode_claude_code, encode_claude_code};
pub use codex::{decode_codex, encode_codex};
pub use dispatch::{NativeSessionPayload, convert_native, decode_native, encode_native};
pub use extension::{
    decode_extension_record, encode_extension_record, verify_session_extension_requirements,
};
pub use kilo::{KiloNativeBundle, decode_kilo, encode_kilo};
pub use pi::{decode_pi, encode_pi};
pub use proto_wire::{ProtoField, ProtoMessage, WireValue};
pub use strix::{
    StrixMessageRow, StrixNativeBundle, compute_strix_fingerprint, decode_strix, encode_strix,
};
pub use t3code::{T3CodeNativeBundle, decode_t3code, encode_t3code};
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

    #[test]
    fn proto_wire_ast_preserves_zero_defaults_unknown_fields_and_agy_example_blobs() {
        let limits = ResourceLimits::default();
        // Proto3 explicit zero-default varint (field 1 = 0), empty string (field 2 = ""),
        // plus unknown field 999 varint 42 -> (999<<3)|0 = 7992 = 0xb8 0x3e, val 42 = 0x2a.
        let wire = vec![0x08, 0x00, 0x12, 0x00, 0xb8, 0x3e, 0x2a];
        let msg = ProtoMessage::decode(&wire, &limits).unwrap();
        assert_eq!(msg.fields.len(), 3);
        assert_eq!(msg.first_varint(1), Some(0));
        assert_eq!(msg.first_string(2).as_deref(), Some(""));
        assert_eq!(msg.first_varint(999), Some(42));
        assert_eq!(msg.encode(), wire);

        // Verify every raw_protobuf_b64 and summary/blob payload in examples/agy.agent-session.json.
        let agy_doc: agent_session_schema::AgentSession =
            serde_json::from_str(include_str!("../../../../examples/agy.agent-session.json"))
                .unwrap();
        for entry in &agy_doc.entries {
            if let Some(b64) = &entry.base().origin.raw_protobuf_b64 {
                let decoded = ProtoMessage::decode_base64(b64, &limits).unwrap();
                assert_eq!(decoded.encode_base64(), *b64);
            }
        }
        let agy_state = agy_doc
            .harness_state
            .as_ref()
            .unwrap()
            .agy
            .as_ref()
            .unwrap();
        let sum_b64 = agy_state.raw_summary_protobuf_b64.as_deref().unwrap();
        assert_eq!(
            ProtoMessage::decode_base64(sum_b64, &limits)
                .unwrap()
                .encode_base64(),
            sum_b64
        );

        // Truncation error & nesting limit checks.
        let trunc_err = ProtoMessage::decode(&[0x0a, 0x05, 0x01], &limits).unwrap_err();
        assert_eq!(trunc_err.kind, agent_session_schema::ErrorKind::CodecError);

        let depth_err =
            ProtoMessage::decode_at_depth(&[0x08, 0x00], limits.max_nesting_depth + 1, &limits)
                .unwrap_err();
        assert_eq!(
            depth_err.kind,
            agent_session_schema::ErrorKind::ResourceLimitExceeded
        );
    }

    #[test]
    fn agy_round_trip_preserves_wire_bytes_correlates_generic_and_keeps_brain_artifacts() {
        let limits = ResourceLimits::default();
        let registry = ExtensionRegistry::new();

        // Explicit zero-default field 1 + field 2 string in raw wire bytes.
        let step0_wire = vec![0x08, 0x00, 0x12, 0x05, b'h', b'e', b'l', b'l', b'o'];
        let mut p1 = ProtoMessage::default();
        p1.push_varint(1, 15);
        p1.push_string(2, "Let me check files.");
        let step1_wire = p1.encode();
        let step2_wire = vec![0x08, 0x80, 0x05, 0x18, 0x03];
        let summary_wire = vec![0x08, 0x00, 0x12, 0x04, b't', b'e', b's', b't'];

        let bundle = AgyNativeBundle {
            conversation_id: Some("conv-agy-1".to_owned()),
            cwd: Some("/workspace/app".to_owned()),
            surface: Some("cli".to_owned()),
            raw_summary_protobuf: Some(summary_wire.clone()),
            has_truncated_mirror: true,
            steps: vec![
                AgyStepRecord {
                    step_index: 0,
                    native_id: Some("0".to_owned()),
                    step_type: "USER_INPUT".to_owned(),
                    timestamp: Some("2026-12-01T10:00:00Z".to_owned()),
                    raw_protobuf: step0_wire.clone(),
                    payload: Some(json!({ "text": "hello" }).as_object().unwrap().clone()),
                    ..Default::default()
                },
                AgyStepRecord {
                    step_index: 1,
                    native_id: Some("1".to_owned()),
                    step_type: "PLANNER_RESPONSE".to_owned(),
                    timestamp: Some("2026-12-01T10:00:01Z".to_owned()),
                    raw_protobuf: step1_wire.clone(),
                    payload: Some(
                        json!({
                            "response": "Checking server.js",
                            "tool_calls": [{
                                "id": "call_grep_1",
                                "name": "grep_search",
                                "arguments": { "Query": "PORT" }
                            }]
                        })
                        .as_object()
                        .unwrap()
                        .clone(),
                    ),
                    ..Default::default()
                },
                AgyStepRecord {
                    step_index: 2,
                    native_id: Some("2".to_owned()),
                    step_type: "GENERIC".to_owned(),
                    timestamp: Some("2026-12-01T10:00:02Z".to_owned()),
                    raw_protobuf: step2_wire.clone(),
                    payload: Some(
                        json!({ "output": "truncated" })
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                    transcript_full_override: Some(json!(
                        "untruncated line from transcript_full.jsonl"
                    )),
                    ..Default::default()
                },
            ],
            brain_artifacts: vec![AgyBrainArtifact {
                id: "art-plan".to_owned(),
                relative_path: "brain/conv-agy-1/implementation_plan.md".to_owned(),
                artifact_type: Some("ARTIFACT_TYPE_IMPLEMENTATION_PLAN".to_owned()),
                title: Some("Plan".to_owned()),
                status: Some("approved".to_owned()),
                content: "# Plan\nShip it.".to_owned(),
                timestamp: Some("2026-12-01T10:00:03Z".to_owned()),
                metadata: None,
            }],
            ..Default::default()
        };

        let decoded = decode_agy(&bundle, &limits).unwrap();
        let report = decoded.session.fidelity_report.as_ref().unwrap();
        assert!(report.degradations.iter().any(|d| {
            d.code
                == agent_session_schema::DegradationCode::Builtin(
                    agent_session_schema::BuiltinDegradationCode::LostToolCallIdLink,
                )
        }));
        if let SessionEntry::ToolExecution(te) = &decoded.session.entries[2] {
            assert_eq!(te.call_id.as_deref(), Some("call_grep_1"));
            assert_eq!(te.tool_name, "grep_search");
            assert_eq!(
                te.base
                    .annotations
                    .as_ref()
                    .unwrap()
                    .get("resolved_from_transcript_full"),
                Some(&json!(true))
            );
        } else {
            panic!("expected ToolExecution at index 2");
        }

        let re_encoded = encode_agy(
            &decoded.session,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Agy)),
            &registry,
            &limits,
        )
        .unwrap();
        assert_eq!(re_encoded.native.raw_summary_protobuf, Some(summary_wire));
        assert_eq!(re_encoded.native.steps.len(), 3);
        assert_eq!(re_encoded.native.steps[0].raw_protobuf, step0_wire);
        assert_eq!(re_encoded.native.steps[1].raw_protobuf, step1_wire);
        assert_eq!(re_encoded.native.steps[2].raw_protobuf, step2_wire);
        assert_eq!(re_encoded.native.brain_artifacts.len(), 1);
    }

    #[test]
    fn t3code_dedups_provider_threads_and_tunnels_codex_losslessly() {
        let limits = ResourceLimits::default();
        let registry = ExtensionRegistry::new();

        let t3_bundle = T3CodeNativeBundle {
            thread_id: Some("thr_1".to_owned()),
            cwd: Some("/repo".to_owned()),
            db_schema_version: Some(149),
            project_id: Some("proj_1".to_owned()),
            provider_threads: vec![
                json!({ "provider": "codex", "provider_thread_id": "pt-1", "status": "running" })
                    .as_object()
                    .unwrap()
                    .clone(),
                json!({ "provider": "codex", "provider_thread_id": "pt-1", "status": "idle" })
                    .as_object()
                    .unwrap()
                    .clone(),
                json!({ "provider": "claudeCode", "provider_thread_id": "pt-2", "status": "completed" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            nodes: vec![
                json!({ "node_id": "node_sub", "parent_stream_id": "main", "name": "Worker", "status": "completed" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            messages: vec![
                json!({ "id": "m1", "role": "user", "text": "Build app", "sequence": 1, "timestamp": "2026-12-01T00:00:00Z" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            runs: vec![json!({ "run_id": "r1" }).as_object().unwrap().clone()],
            ..Default::default()
        };

        let decoded_t3 = decode_t3code(&t3_bundle, &limits).unwrap();
        assert_eq!(
            decoded_t3
                .session
                .session
                .provider_bindings
                .as_ref()
                .unwrap()
                .len(),
            2
        );
        assert_eq!(decoded_t3.session.streams.len(), 2);
        let re_encoded = encode_t3code(
            &decoded_t3.session,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::T3Code)),
            &registry,
            &limits,
        )
        .unwrap();
        assert_eq!(re_encoded.native.runs.len(), 1);
        assert_eq!(re_encoded.native.messages, t3_bundle.messages);

        // Cross-harness hub tunneling: Codex -> T3Code Hub -> Codex
        let codex_jsonl = concat!(
            r#"{"timestamp":"2026-10-01T14:22:10Z","ordinal":0,"type":"session_meta","payload":{"session_id":"cx-9","cwd":"/app","cli_version":"0.159.2"}}"#,
            "\n",
            r#"{"timestamp":"2026-10-01T14:22:12Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Hi"}]}}"#,
            "\n"
        );
        let cx_payload = NativeSessionPayload::Codex(CodexNativeBundle {
            rollout_jsonl: codex_jsonl.to_owned(),
            rollout_id: Some("cx-9".to_owned()),
            ..Default::default()
        });
        let mut to_t3 = LowerOptions::new(HarnessName::Builtin(BuiltinHarness::T3Code));
        to_t3.tunnel_policy = TunnelPolicy::Force;
        let t3_hub = convert_native(
            &cx_payload,
            BuiltinHarness::T3Code,
            &to_t3,
            &registry,
            &limits,
        )
        .unwrap();
        assert!(t3_hub.fidelity_report.lossless);
        assert_eq!(t3_hub.fidelity_report.mode, Some(FidelityMode::Tunneled));

        let round_back = convert_native(
            &t3_hub.native,
            BuiltinHarness::Codex,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Codex)),
            &registry,
            &limits,
        )
        .unwrap();
        assert_eq!(
            round_back.fidelity_report.mode,
            Some(FidelityMode::Tunneled)
        );
        if let NativeSessionPayload::Codex(recovered) = round_back.native {
            assert_eq!(recovered.rollout_jsonl, codex_jsonl);
        } else {
            panic!("expected Codex payload back from T3Code tunnel");
        }
    }

    #[test]
    fn strix_and_kilo_round_trip_and_tunnel_losslessly() {
        let limits = ResourceLimits::default();
        let registry = ExtensionRegistry::new();

        let mut parent_of = std::collections::BTreeMap::new();
        parent_of.insert("agent-root".to_owned(), None);
        parent_of.insert("agent-child".to_owned(), Some("agent-root".to_owned()));
        parent_of.insert("agent-leaf".to_owned(), Some("agent-child".to_owned()));
        let mut statuses = std::collections::BTreeMap::new();
        statuses.insert("agent-root".to_owned(), "completed".to_owned());
        statuses.insert("agent-child".to_owned(), "completed".to_owned());
        statuses.insert("agent-leaf".to_owned(), "idle".to_owned());

        let strix_bundle = StrixNativeBundle {
            run_name: Some("pentest-run-1".to_owned()),
            cwd: Some("/target".to_owned()),
            coordinator_snapshot: Some(agent_session_schema::StrixCoordinatorSnapshot {
                parent_of: Some(parent_of),
                statuses: Some(statuses),
                ..Default::default()
            }),
            agent_messages: vec![
                StrixMessageRow {
                    id: 1,
                    agent_id: "agent-root".to_owned(),
                    seq: 0,
                    role: "user".to_owned(),
                    content: json!("Audit API"),
                    timestamp: Some("2026-12-10T20:00:00Z".to_owned()),
                    native_type: Some("message:user".to_owned()),
                    raw: None,
                },
                StrixMessageRow {
                    id: 2,
                    agent_id: "agent-leaf".to_owned(),
                    seq: 1,
                    role: "tool".to_owned(),
                    content: json!([{"type":"media","media_type":"image","mime_type":"image/png","encoding":"elided","elided_placeholder":"[elided]"}]),
                    timestamp: Some("2026-12-10T20:01:00Z".to_owned()),
                    native_type: Some("function_call_output".to_owned()),
                    raw: None,
                },
                StrixMessageRow {
                    id: 10,
                    agent_id: "agent-root".to_owned(),
                    seq: 2,
                    role: "system".to_owned(),
                    content: json!("<conversation-checkpoint>SSRF found</conversation-checkpoint>"),
                    timestamp: Some("2026-12-10T20:05:00Z".to_owned()),
                    native_type: Some("conversation_checkpoint".to_owned()),
                    raw: None,
                },
            ],
            vulnerabilities_json: Some(json!([{"id": "STR-1"}])),
            ..Default::default()
        };

        let decoded_strix = decode_strix(&strix_bundle, &limits).unwrap();
        assert_eq!(decoded_strix.session.streams.len(), 3);
        let leaf_stream = decoded_strix
            .session
            .streams
            .iter()
            .find(|s| s.id == "agent-leaf")
            .unwrap();
        assert_eq!(leaf_stream.depth, Some(2));
        let strix_cursor = decoded_strix
            .session
            .session
            .sync_cursors
            .as_ref()
            .unwrap()
            .get(&HarnessName::Builtin(BuiltinHarness::Strix))
            .unwrap();
        let (cnt, fid, fhash) = compute_strix_fingerprint(&strix_bundle.agent_messages).unwrap();
        assert_eq!(strix_cursor.native_row_count, Some(cnt));
        assert_eq!(strix_cursor.native_first_row_id, fid);
        assert_eq!(strix_cursor.native_first_row_hash, fhash);
        assert_eq!(strix_cursor.compaction_epoch, Some(1));

        let kilo_bundle = KiloNativeBundle {
            db_channel: Some("kilo.db".to_owned()),
            native_session_id: Some("ses_1".to_owned()),
            cwd: Some("/billing".to_owned()),
            v1_messages: vec![
                json!({ "id": "msg_1", "timestamp": "2026-12-12T11:00:00Z", "data": { "role": "user", "text": "Hello Kilo" } })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            // Dual-write V2 mirror sharing message_id="msg_1" must be deduplicated semantically while preserved raw.
            v2_events: vec![
                json!({ "id": "evt_1", "message_id": "msg_1", "type": "user", "timestamp": "2026-12-12T11:00:00Z" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            todos: vec![
                json!({ "id": "todo_1", "status": "in_progress", "content": "1. Fix bug" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            ..Default::default()
        };
        let decoded_kilo = decode_kilo(&kilo_bundle, &limits).unwrap();
        // 1 deduplicated user entry + 1 todo plan entry = 2 semantic entries (not 3).
        assert_eq!(decoded_kilo.session.entries.len(), 2);
        let kilo_state = decoded_kilo
            .session
            .harness_state
            .as_ref()
            .unwrap()
            .kilo
            .as_ref()
            .unwrap();
        assert_eq!(kilo_state.raw_events.as_ref().unwrap().len(), 1);
        let re_encoded_kilo = encode_kilo(
            &decoded_kilo.session,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Kilo)),
            &registry,
            &limits,
        )
        .unwrap();
        assert_eq!(re_encoded_kilo.native.v1_messages, kilo_bundle.v1_messages);
        assert_eq!(re_encoded_kilo.native.v2_events, kilo_bundle.v2_events);

        // Cross-harness lossless tunneling: Claude Code -> Kilo Hub -> Claude Code.
        let cc_jsonl = concat!(
            r#"{"type":"user","uuid":"cu1","parentUuid":null,"timestamp":"2026-12-12T12:00:00Z","sessionId":"cc-9","cwd":"/app","message":{"role":"user","content":[{"type":"text","text":"Tunnel me"}]}}"#,
            "\n"
        );
        let cc_payload = NativeSessionPayload::ClaudeCode(ClaudeCodeNativeBundle {
            main_jsonl: cc_jsonl.to_owned(),
            ..Default::default()
        });
        let mut to_kilo = LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Kilo));
        to_kilo.tunnel_policy = TunnelPolicy::Force;
        let kilo_hub = convert_native(
            &cc_payload,
            BuiltinHarness::Kilo,
            &to_kilo,
            &registry,
            &limits,
        )
        .unwrap();
        assert!(kilo_hub.fidelity_report.lossless);
        assert_eq!(kilo_hub.fidelity_report.mode, Some(FidelityMode::Tunneled));

        let back_to_cc = convert_native(
            &kilo_hub.native,
            BuiltinHarness::ClaudeCode,
            &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::ClaudeCode)),
            &registry,
            &limits,
        )
        .unwrap();
        assert!(back_to_cc.fidelity_report.lossless);
        assert_eq!(
            back_to_cc.fidelity_report.mode,
            Some(FidelityMode::Tunneled)
        );
        if let NativeSessionPayload::ClaudeCode(recovered) = back_to_cc.native {
            assert_eq!(recovered.main_jsonl, cc_jsonl);
        } else {
            panic!("expected ClaudeCode payload back from Kilo tunnel");
        }
    }

    #[test]
    fn cross_harness_tool_call_and_error_round_trip() {
        let limits = ResourceLimits::default();
        let registry = ExtensionRegistry::new();

        let session: agent_session_schema::AgentSession = serde_json::from_value(json!({
            "spec_version": agent_session_schema::SPEC_VERSION,
            "session": {
                "id": "as-cross-tool-test",
                "created_at": "2026-10-10T10:00:00Z",
                "updated_at": "2026-10-10T10:01:00Z",
                "workspace": {
                    "cwd": "/workspace/app",
                    "git": { "branch": "main" }
                },
                "origin": {
                    "harness": "claude-code",
                    "native_session_id": "cc-cross-1"
                }
            },
            "streams": [
                { "id": "main", "kind": "main", "depth": 0, "status": "idle" }
            ],
            "entries": [
                {
                    "id": "e1",
                    "stream_id": "main",
                    "seq": 0,
                    "kind": "user_message",
                    "timestamp": "2026-10-10T10:00:00Z",
                    "content": [{ "type": "text", "text": "Write secret" }],
                    "origin": { "harness": "claude-code", "native_id": "n0" }
                },
                {
                    "id": "e2",
                    "stream_id": "main",
                    "seq": 1,
                    "parent_id": "e1",
                    "kind": "assistant_message",
                    "timestamp": "2026-10-10T10:00:10Z",
                    "content": [
                        {
                            "type": "tool_call",
                            "call_id": "c_write",
                            "name": "Write",
                            "canonical_tool": "write_file",
                            "arguments": { "file_path": "./secrets/token.txt" }
                        }
                    ],
                    "origin": { "harness": "claude-code", "native_id": "n1" }
                },
                {
                    "id": "e3",
                    "stream_id": "main",
                    "seq": 2,
                    "parent_id": "e2",
                    "kind": "tool_execution",
                    "timestamp": "2026-10-10T10:00:15Z",
                    "call_id": "c_write",
                    "tool_name": "Write",
                    "canonical_tool": "write_file",
                    "status": "rejected",
                    "is_error": true,
                    "content": [
                        { "type": "text", "text": "Permission to use Write has been denied by policy." }
                    ],
                    "origin": { "harness": "claude-code", "native_id": "n2" }
                }
            ]
        }))
        .unwrap();

        for target in [
            BuiltinHarness::Agy,
            BuiltinHarness::T3Code,
            BuiltinHarness::Strix,
            BuiltinHarness::Kilo,
        ] {
            let mut opts = LowerOptions::new(HarnessName::Builtin(target));
            opts.tunnel_policy = TunnelPolicy::Disabled;
            let encoded = encode_native(&session, target, &opts, &registry, &limits)
                .unwrap_or_else(|e| panic!("{}: encode failed: {e}", target.as_str()));
            let decoded = decode_native(&encoded.native, &limits)
                .unwrap_or_else(|e| panic!("{}: decode failed: {e}", target.as_str()));

            let mut saw_file_path = false;
            let mut saw_error_denial = false;
            for entry in &decoded.session.entries {
                match entry {
                    SessionEntry::AssistantMessage(a) => {
                        for block in &a.content {
                            if let agent_session_schema::ContentBlock::ToolCall(tc) = block
                                && tc
                                    .arguments
                                    .as_ref()
                                    .and_then(|m| m.get("file_path"))
                                    .and_then(serde_json::Value::as_str)
                                    == Some("./secrets/token.txt")
                            {
                                saw_file_path = true;
                            }
                            if let agent_session_schema::ContentBlock::ToolResult(tr) = block
                                && tr.is_error == Some(true)
                            {
                                saw_error_denial = true;
                            }
                        }
                    }
                    SessionEntry::ToolExecution(te) => {
                        if te
                            .arguments
                            .as_ref()
                            .and_then(|m| m.get("file_path"))
                            .and_then(serde_json::Value::as_str)
                            == Some("./secrets/token.txt")
                        {
                            saw_file_path = true;
                        }
                        if te.is_error == Some(true)
                            || matches!(
                                te.status,
                                agent_session_schema::ToolExecutionStatus::Error
                                    | agent_session_schema::ToolExecutionStatus::Rejected
                            )
                        {
                            saw_error_denial = true;
                        }
                    }
                    _ => {}
                }
            }

            assert!(
                saw_file_path,
                "{}: lost file_path argument",
                target.as_str()
            );
            assert!(
                saw_error_denial,
                "{}: lost tool error/denial status",
                target.as_str()
            );
        }
    }
}
