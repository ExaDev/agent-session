//! Sans-I/O canonical IR graph normalization, incremental streaming, lossless tunneling,
//! lowering, delta-sync planning, query/diff/handoff, and pluggable secret redaction.

#![forbid(unsafe_code)]

pub mod diff;
pub mod graph;
pub mod handoff;
pub mod lowering;
pub mod query;
pub mod redact;
pub mod stream;
pub mod sync_plan;
pub mod tunnel;

pub use diff::{LeafDiff, SessionDiff, diff_sessions};
pub use graph::{
    ActiveBranchView, fold_codex_ui_mirrors, list_streams, normalize_claude_streaming_fragments,
    traverse_active_branch,
};
pub use handoff::{HandoffBundle, HandoffOptions, build_handoff};
pub use lowering::{LowerOptions, TunnelPolicy, lower_session};
pub use query::{
    ToolCallSummary, TranscriptQueryResult, extract_permission_events, filter_entries,
    query_transcript,
};
pub use redact::{
    RedactOptions, RedactionPatternBundle, RedactionRule, RedactionSummary, Redactor,
};
pub use stream::{
    DecodedStreamBatch, IncompleteTail, StreamDecoder, compact_stream_frames,
    materialize_stream_frames,
};
pub use sync_plan::{
    ConflictPolicy, PeerSnapshot, ProjectionLedger, ProjectionRecord, SyncAction, SyncPlan,
    entry_content_fingerprint, plan_delta_sync,
};
pub use tunnel::{pack_tunnel_envelope, unpack_tunnel_envelope};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session_schema::{
        AgentSession, AssistantMessageEntry, BuiltinHarness, ContentBlock, ContextEditEntry,
        ContextEditOperation, CustomData, CustomEntry, EntryBase, EntryOrigin, ErrorKind,
        ExtensionRegistry, FidelityMode, HarnessName, NativeRowId, ReasoningBlock, ResourceLimits,
        SessionEntry, StreamFrame, SyncCursor, TextBlock, TunnelEncoding, UserMessageEntry,
    };
    use serde_json::json;
    use std::collections::BTreeMap;

    const CLAUDE_EXAMPLE: &str =
        include_str!("../../../../examples/claude-code.agent-session.json");
    const CODEX_EXAMPLE: &str = include_str!("../../../../examples/codex.agent-session.json");
    const CORE_STREAM: &str =
        include_str!("../../../../examples/session-stream.agent-session.jsonl");
    const STRIX_EXAMPLE: &str = include_str!("../../../../examples/strix.agent-session.json");

    #[test]
    fn claude_fragment_dedupe_and_context_edit_branch_traversal() {
        let mut session: AgentSession = serde_json::from_str(CLAUDE_EXAMPLE).unwrap();
        let dup_base = session.entries[2].base().clone();
        let frag1 = SessionEntry::AssistantMessage(AssistantMessageEntry {
            base: EntryBase {
                id: "cc-frag-1".to_owned(),
                seq: 1,
                ..dup_base.clone()
            },
            content: vec![ContentBlock::Text(TextBlock {
                text: "partial".to_owned(),
                synthetic: None,
                ignored: None,
            })],
            message_id: Some("msg_streaming_1".to_owned()),
            model: None,
            thinking_level: None,
            stop_reason: None,
            usage: None,
            synthetic: None,
            error: None,
            snapshot_ref: None,
        });
        let frag2 = SessionEntry::AssistantMessage(AssistantMessageEntry {
            base: EntryBase {
                id: "cc-frag-2".to_owned(),
                seq: 2,
                parent_id: Some("cc-frag-1".to_owned()),
                ..dup_base
            },
            content: vec![ContentBlock::Text(TextBlock {
                text: "final merged".to_owned(),
                synthetic: None,
                ignored: None,
            })],
            message_id: Some("msg_streaming_1".to_owned()),
            model: None,
            thinking_level: None,
            stop_reason: Some("end_turn".to_owned()),
            usage: None,
            synthetic: None,
            error: None,
            snapshot_ref: None,
        });
        session.entries.push(frag1);
        session.entries.push(frag2);

        let deduped = normalize_claude_streaming_fragments(&session);
        assert!(!deduped.entries.iter().any(|e| e.base().id == "cc-frag-1"));
        assert!(deduped.entries.iter().any(|e| e.base().id == "cc-frag-2"));
        assert!(
            !deduped
                .harness_state
                .as_ref()
                .unwrap()
                .claude_code
                .as_ref()
                .unwrap()
                .raw_line_archive
                .as_ref()
                .unwrap()
                .is_empty()
        );

        let target_id = deduped.entries[1].base().id.clone();
        let mut edited = deduped.clone();
        let leaf_id = edited.entries.last().unwrap().base().id.clone();
        let edit_entry = SessionEntry::ContextEdit(ContextEditEntry {
            base: EntryBase {
                id: "ctx-omit-1".to_owned(),
                stream_id: edited.streams[0].id.clone(),
                seq: 999,
                parent_id: Some(leaf_id.clone()),
                logical_parent_id: None,
                timestamp: "2026-12-16T12:00:00Z".to_owned(),
                completed_at: None,
                origin: EntryOrigin {
                    harness: HarnessName::Builtin(BuiltinHarness::Pi),
                    native_id: None,
                    native_type: None,
                    native_stream_id: None,
                    native_seq: None,
                    raw: None,
                    raw_protobuf_b64: None,
                    extra_fields: None,
                },
                annotations: None,
            },
            target_entry_id: target_id.clone(),
            operation: ContextEditOperation::Omit,
            replacement_content: None,
        });
        edited.entries.push(edit_entry);
        edited.streams[0].active_leaf_id = Some("ctx-omit-1".to_owned());

        let view = traverse_active_branch(&edited, None, true, false).unwrap();
        assert!(view.omitted_entry_ids.contains(&target_id));
        assert!(!view.entries.iter().any(|e| e.base().id == target_id));
    }

    #[test]
    fn codex_ui_mirror_folding_and_stream_incomplete_tail_and_compaction() {
        let mut codex: AgentSession = serde_json::from_str(CODEX_EXAMPLE).unwrap();
        let baseline_folded_len = fold_codex_ui_mirrors(&codex).len();
        assert!(baseline_folded_len < codex.entries.len());
        let mut mirror = codex.entries[2].clone();
        mirror.base_mut().id = "codex-mirror-dup".to_owned();
        let mut ann = serde_json::Map::new();
        ann.insert("codex_ui_mirror".to_owned(), json!(true));
        mirror.base_mut().annotations = Some(ann);
        codex.entries.push(mirror);

        let folded = fold_codex_ui_mirrors(&codex);
        assert_eq!(folded.len(), baseline_folded_len);

        let half = CORE_STREAM.len() / 2;
        let mut dec = StreamDecoder::new(ResourceLimits::new());
        let batch1 = dec.push_chunk(&CORE_STREAM.as_bytes()[..half]).unwrap();
        assert!(batch1.incomplete_tail.is_some());
        let batch2 = dec.push_chunk(&CORE_STREAM.as_bytes()[half..]).unwrap();
        assert!(batch2.incomplete_tail.is_none());

        let mut all_frames = batch1.frames;
        all_frames.extend(batch2.frames);
        let materialized = materialize_stream_frames(&all_frames).unwrap();
        assert!(!materialized.entries.is_empty());

        let compacted = compact_stream_frames(&all_frames, None).unwrap();
        assert_eq!(
            compacted.first().map(StreamFrame::frame_kind),
            Some("header")
        );
    }

    #[test]
    fn tunnel_pack_unpack_and_tamper_detection_and_lowering_modes() {
        let mut session: AgentSession = serde_json::from_str(CLAUDE_EXAMPLE).unwrap();
        let limits = ResourceLimits::new();
        let registry = ExtensionRegistry::new();

        let env = pack_tunnel_envelope(
            &session,
            TunnelEncoding::GzipBase64,
            Some("2026-12-16T12:00:00Z".to_owned()),
        )
        .unwrap();
        let unpacked = unpack_tunnel_envelope(&env, &limits).unwrap();
        assert_eq!(unpacked.session.id, session.session.id);

        let mut tampered = env.clone();
        tampered.checksum_sha256 =
            Some("ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff".to_owned());
        let err = unpack_tunnel_envelope(&tampered, &limits).unwrap_err();
        assert_eq!(err.kind, ErrorKind::IntegrityMismatchError);

        let mut to_pi = LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Pi));
        to_pi.created_at = Some("2026-12-16T12:00:00Z".to_owned());
        let (tunneled, report) = lower_session(&session, &to_pi, &registry).unwrap();
        assert!(report.lossless);
        assert_eq!(report.mode, Some(FidelityMode::Tunneled));
        assert!(tunneled.entries.iter().any(|e| matches!(
            e,
            SessionEntry::Custom(CustomEntry {
                custom_type,
                participates_in_context: false,
                data: Some(CustomData::Tunnel(_)),
                ..
            }) if custom_type == agent_session_schema::TUNNEL_ENVELOPE_CUSTOM_TYPE
        )));

        // Inject crypto reasoning block to test semantic degradation and strict refusal.
        session
            .entries
            .push(SessionEntry::AssistantMessage(AssistantMessageEntry {
                base: EntryBase {
                    id: "crypto-msg".to_owned(),
                    stream_id: session.streams[0].id.clone(),
                    seq: 99,
                    parent_id: None,
                    logical_parent_id: None,
                    timestamp: "2026-12-16T12:00:00Z".to_owned(),
                    completed_at: None,
                    origin: session
                        .session
                        .origin
                        .clone()
                        .harness
                        .into_origin_for_test(),
                    annotations: None,
                },
                content: vec![ContentBlock::Reasoning(ReasoningBlock {
                    text: Some("step-by-step".to_owned()),
                    redacted: None,
                    signature: Some("sig_secret_abc".to_owned()),
                    encrypted_content: None,
                    provider_metadata: None,
                    raw_thinking: None,
                })],
                message_id: None,
                model: None,
                thinking_level: None,
                stop_reason: None,
                usage: None,
                synthetic: None,
                error: None,
                snapshot_ref: None,
            }));

        let mut strict_codex = LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Codex));
        strict_codex.strict_lossless = true;
        let strict_err = lower_session(&session, &strict_codex, &registry).unwrap_err();
        assert_eq!(strict_err.kind, ErrorKind::StrictLosslessRefusal);
        assert_eq!(strict_err.exit_code(), 4);
    }

    trait OriginTestExt {
        fn into_origin_for_test(self) -> EntryOrigin;
    }
    impl OriginTestExt for HarnessName {
        fn into_origin_for_test(self) -> EntryOrigin {
            EntryOrigin {
                harness: self,
                native_id: None,
                native_type: None,
                native_stream_id: None,
                native_seq: None,
                raw: None,
                raw_protobuf_b64: None,
                extra_fields: None,
            }
        }
    }

    #[test]
    fn sync_planner_suppresses_echoes_and_detects_strix_compaction_and_conflicts() {
        let mut session: AgentSession = serde_json::from_str(STRIX_EXAMPLE).unwrap();
        let strix_h = HarnessName::Builtin(BuiltinHarness::Strix);
        let codex_h = HarnessName::Builtin(BuiltinHarness::Codex);
        let mut cursors = BTreeMap::new();
        cursors.insert(
            strix_h.clone(),
            SyncCursor {
                native_row_count: Some(10),
                native_first_row_id: Some(NativeRowId::Integer(1)),
                native_first_row_hash: Some("aaa".to_owned()),
                compaction_epoch: Some(1),
                ..Default::default()
            },
        );
        session.session.sync_cursors = Some(cursors);

        let inbound = SessionEntry::UserMessage(UserMessageEntry {
            base: EntryBase {
                id: "cand-1".to_owned(),
                stream_id: session.streams[0].id.clone(),
                seq: 50,
                parent_id: None,
                logical_parent_id: None,
                timestamp: "2026-12-16T12:01:00Z".to_owned(),
                completed_at: None,
                origin: EntryOrigin {
                    harness: codex_h.clone(),
                    native_id: Some("codex-minted-uuid".to_owned()),
                    native_type: None,
                    native_stream_id: None,
                    native_seq: None,
                    raw: None,
                    raw_protobuf_b64: None,
                    extra_fields: None,
                },
                annotations: None,
            },
            content: vec![ContentBlock::Text(TextBlock {
                text: "echoed turn".to_owned(),
                synthetic: None,
                ignored: None,
            })],
            source: None,
            delivery: None,
            prompt_id: None,
            xml_envelope: None,
            attachments: None,
        });
        let fp = entry_content_fingerprint(&inbound).unwrap();
        let mut ledger = ProjectionLedger::new();
        ledger.record_projection(ProjectionRecord {
            canonical_entry_id: "orig-canonical-99".to_owned(),
            target_harness: codex_h.clone(),
            projected_native_id: "codex-minted-uuid".to_owned(),
            projected_content_hash: fp,
        });

        let peers = vec![
            PeerSnapshot {
                harness: strix_h,
                observed_cursor: SyncCursor::default(),
                observed_row_count: Some(3),
                observed_first_row_id: Some(NativeRowId::Integer(1)),
                observed_first_row_hash: Some("bbb".to_owned()),
                inbound_entries: Vec::new(),
                base_canonical_entry_id: None,
                observed_at: "2026-12-16T12:02:00Z".to_owned(),
            },
            PeerSnapshot {
                harness: codex_h,
                observed_cursor: SyncCursor::default(),
                observed_row_count: None,
                observed_first_row_id: None,
                observed_first_row_hash: None,
                inbound_entries: vec![inbound],
                base_canonical_entry_id: None,
                observed_at: "2026-12-16T12:02:00Z".to_owned(),
            },
        ];

        let plan = plan_delta_sync(&session, &peers, &ledger, ConflictPolicy::ForkBranch).unwrap();
        assert_eq!(plan.echoed_suppressed, 1);
        assert!(
            plan.actions
                .iter()
                .any(|a| matches!(a, SyncAction::AppendCompactionEpoch { new_epoch: 2, .. }))
        );
    }

    #[test]
    fn query_trilean_filter_diff_handoff_and_redaction_work() {
        let mut session: AgentSession = serde_json::from_str(CODEX_EXAMPLE).unwrap();
        let registry = ExtensionRegistry::new();

        let q = query_transcript(&session, None).unwrap();
        assert!(q.user_request.is_some());
        assert!(q.latest_tool_call.is_some());

        let pred = json!({
            "kind": "textCompare",
            "op": "equals",
            "left": { "kind": "reference", "key": "kind" },
            "right": { "kind": "textLiteral", "value": "user_message" }
        });
        let users_only = filter_entries(&session.entries, &pred).unwrap();
        assert!(!users_only.is_empty());
        assert!(users_only.iter().all(|e| e.kind() == "user_message"));

        let diff = diff_sessions(&session, &session);
        assert!(diff.identical);

        let handoff = build_handoff(
            &session,
            &HandoffOptions {
                target_harness: Some(HarnessName::Builtin(BuiltinHarness::ClaudeCode)),
                ..Default::default()
            },
            &registry,
        )
        .unwrap();
        assert!(!handoff.recent_entries.is_empty());

        session.session.workspace.cwd = "/home/alice/secret-repo".to_owned();
        if let Some(SessionEntry::UserMessage(u)) = session
            .entries
            .iter_mut()
            .find(|e| e.kind() == "user_message")
        {
            u.content.push(ContentBlock::Text(TextBlock {
                text: "token sk-proj-supersecretkey1234567890".to_owned(),
                synthetic: None,
                ignored: None,
            }));
        }
        let mut redactor = Redactor::with_builtin_rules();
        let bundle_json = r##"[
          {
            "id": "agent_comms_web_pairing_secret",
            "description": "Pairing secret test",
            "pattern": "#pairingSecret=[A-Za-z0-9_+/=-]{8,}",
            "replacement": "[REDACTED:PAIRING_SECRET]",
            "target_fields": ["content"]
          }
        ]"##;
        redactor.add_bundle_json(bundle_json).unwrap();
        if let Some(SessionEntry::UserMessage(u)) = session
            .entries
            .iter_mut()
            .find(|e| e.kind() == "user_message")
        {
            u.content.push(ContentBlock::Text(TextBlock {
                text: "http://127.0.0.1:9999/#pairingSecret=AbCdEfGh12345678".to_owned(),
                synthetic: None,
                ignored: None,
            }));
        }
        let (redacted, summary) = redactor
            .redact_session(&session, &RedactOptions::default())
            .unwrap();
        assert!(summary.pattern_replacements >= 3);
        assert!(
            summary
                .matched_rule_ids
                .iter()
                .any(|id| id == "agent_comms_web_pairing_secret")
        );
        assert!(redacted.session.workspace.cwd.contains("/home/<redacted>"));
    }

    #[test]
    fn sync_planner_handles_concurrent_forks_and_strict_linear_refusal() {
        let session: AgentSession = serde_json::from_str(STRIX_EXAMPLE).unwrap();
        let codex_h = HarnessName::Builtin(BuiltinHarness::Codex);
        let pi_h = HarnessName::Builtin(BuiltinHarness::Pi);

        let entry_a = SessionEntry::UserMessage(UserMessageEntry {
            base: EntryBase {
                id: "new-a".to_owned(),
                stream_id: session.streams[0].id.clone(),
                seq: 100,
                parent_id: None,
                logical_parent_id: None,
                timestamp: "2026-12-16T12:10:00Z".to_owned(),
                completed_at: None,
                origin: codex_h.clone().into_origin_for_test(),
                annotations: None,
            },
            content: vec![ContentBlock::Text(TextBlock {
                text: "branch A".to_owned(),
                synthetic: None,
                ignored: None,
            })],
            source: None,
            delivery: None,
            prompt_id: None,
            xml_envelope: None,
            attachments: None,
        });
        let entry_b = SessionEntry::UserMessage(UserMessageEntry {
            base: EntryBase {
                id: "new-b".to_owned(),
                stream_id: session.streams[0].id.clone(),
                seq: 100,
                parent_id: None,
                logical_parent_id: None,
                timestamp: "2026-12-16T12:10:01Z".to_owned(),
                completed_at: None,
                origin: pi_h.clone().into_origin_for_test(),
                annotations: None,
            },
            content: vec![ContentBlock::Text(TextBlock {
                text: "branch B".to_owned(),
                synthetic: None,
                ignored: None,
            })],
            source: None,
            delivery: None,
            prompt_id: None,
            xml_envelope: None,
            attachments: None,
        });

        let peers = vec![
            PeerSnapshot {
                harness: codex_h,
                observed_cursor: SyncCursor::default(),
                observed_row_count: None,
                observed_first_row_id: None,
                observed_first_row_hash: None,
                inbound_entries: vec![entry_a],
                base_canonical_entry_id: None,
                observed_at: "2026-12-16T12:10:05Z".to_owned(),
            },
            PeerSnapshot {
                harness: pi_h,
                observed_cursor: SyncCursor::default(),
                observed_row_count: None,
                observed_first_row_id: None,
                observed_first_row_hash: None,
                inbound_entries: vec![entry_b],
                base_canonical_entry_id: None,
                observed_at: "2026-12-16T12:10:05Z".to_owned(),
            },
        ];

        let ledger = ProjectionLedger::new();
        let err =
            plan_delta_sync(&session, &peers, &ledger, ConflictPolicy::StrictLinear).unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConflictError);
        assert_eq!(err.exit_code(), 3);

        let plan = plan_delta_sync(&session, &peers, &ledger, ConflictPolicy::ForkBranch).unwrap();
        assert!(plan.actions.iter().any(|a| matches!(
            a,
            SyncAction::ForkDivergentBranch {
                new_stream,
                attached_entries,
                ..
            } if attached_entries.len() == 1 && attached_entries[0].base().stream_id == new_stream.id
        )));
    }
}
