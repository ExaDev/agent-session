//! Tier-2 native OS discovery, filesystem/zstd/SQLite WAL adapters, transactional backup
//! orchestration, `agent-shim` identity isolation, and [`CustomAdapter`] plugin registration.

#![forbid(unsafe_code)]

pub mod agy;
pub mod claude_code;
pub mod codex;
pub mod kilo;
pub mod pi;
pub mod strix;
pub mod t3code;
pub mod traits;

pub use agy::AgyAdapter;
pub use claude_code::ClaudeCodeAdapter;
pub use codex::CodexAdapter;
pub use kilo::KiloAdapter;
pub use pi::PiAdapter;
pub use strix::{StrixAdapter, read_strix_fingerprint};
pub use t3code::T3CodeAdapter;
pub use traits::{
    AdapterContext, AdapterRegistry, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter,
    DiscoveredSession, HarnessAdapter, commit_atomic_files, commit_sqlite_and_sidecars,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session_codecs::CodecDecodeOutput;
    use agent_session_core::TunnelPolicy;
    use agent_session_schema::{BuiltinHarness, Error, ErrorKind, FidelityMode, HarnessName};
    use agent_session_store::{
        BackupRequest, BackupTargetSpec, ENV_AGENT_SHIM_HOME, ENV_AGENT_SHIM_IDENTITY_ID,
        EnvSnapshot, FixedClockPort, OsIdentityPort, OsLockBackupPort, OsStoragePort,
        compress_zstd, write_atomic,
    };
    use serde_json::{Map, json};
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-session-adapters-{label}-{}-{seq}",
                std::process::id()
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn codex_jsonl_and_zst_round_trip_and_decompression_cap() {
        let dir = TempDir::new("codex-zst");
        let sessions_dir = dir.path.join("codex/2026/10/01");
        let zst_path = sessions_dir.join("rollout-2026-10-01-t1.jsonl.zst");

        let raw_jsonl = concat!(
            r#"{"timestamp":"2026-10-01T14:22:10Z","ordinal":0,"type":"session_meta","payload":{"session_id":"t1","cwd":"/workspace/app","cli_version":"0.159.2"}}"#,
            "\n",
            r#"{"timestamp":"2026-10-01T14:22:12Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Check tests"}]}}"#,
            "\n"
        );
        let compressed = compress_zstd(raw_jsonl.as_bytes(), 3).unwrap();
        write_atomic(&zst_path, &compressed).unwrap();

        // Also seed a subagent rollout that must NOT appear as top-level discovered session.
        let sub_path = sessions_dir.join("subagents/sub-1.jsonl");
        let sub_jsonl = concat!(
            r#"{"timestamp":"2026-10-01T14:22:13Z","ordinal":0,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Subagent ok"}]}}"#,
            "\n"
        );
        write_atomic(&sub_path, sub_jsonl.as_bytes()).unwrap();

        let mut ctx = AdapterContext::os_default(dir.path.join("state"));
        let adapter = CodexAdapter;

        let discovered = adapter.discover(&[dir.path.join("codex")], &ctx).unwrap();
        assert_eq!(discovered.len(), 1);
        assert!(discovered[0].is_compressed);
        assert_eq!(discovered[0].path, zst_path);

        let decoded = adapter.read(&zst_path, &ctx).unwrap();
        assert_eq!(decoded.session.entries.len(), 3);
        assert_eq!(decoded.session.streams.len(), 2);

        // Enforce decompression bomb cap (`max_decompressed_bytes`).
        ctx.limits.max_decompressed_bytes = 32;
        let cap_err = adapter.read(&zst_path, &ctx).unwrap_err();
        assert_eq!(cap_err.kind, ErrorKind::ResourceLimitExceeded);
        assert_eq!(cap_err.code, "MAX_DECOMPRESSED_BYTES_EXCEEDED");

        // Reset limit and write out to plain `.jsonl` + backup verification.
        ctx.limits.max_decompressed_bytes = 64 * 1024 * 1024;
        let out_jsonl = dir.path.join("out/rollout-copy.jsonl");
        let opts = AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Codex));
        let outcome = adapter
            .write(&decoded.session, &out_jsonl, &opts, &ctx)
            .unwrap();
        assert!(outcome.backup_id.is_some());
        assert_eq!(fs::read_to_string(&out_jsonl).unwrap(), raw_jsonl);
        assert_eq!(
            fs::read_to_string(dir.path.join("out/subagents/sub-1.jsonl")).unwrap(),
            sub_jsonl
        );
    }

    #[test]
    fn claude_adapter_isolates_identities_follows_symlinks_and_excludes_archives() {
        let dir = TempDir::new("claude-identities");
        let shim_home = dir.path.join(".agent-shim");
        let work_root = shim_home.join("identities/work");
        let personal_root = shim_home.join("identities/personal");
        let shared_projects = dir.path.join("shared/projects/proj-a");

        fs::create_dir_all(&work_root).unwrap();
        fs::create_dir_all(&personal_root).unwrap();
        fs::create_dir_all(&shared_projects).unwrap();

        let live_path = shared_projects.join("cc-live.jsonl");
        let live_jsonl = concat!(
            r#"{"type":"user","uuid":"u1","parentUuid":null,"timestamp":"2026-10-05T09:10:00Z","sessionId":"cc-live","cwd":"/repo","message":{"role":"user","content":[{"type":"text","text":"Hi"}]}}"#,
            "\n"
        );
        write_atomic(&live_path, live_jsonl.as_bytes()).unwrap();
        write_atomic(
            &shared_projects.join("cc-live/subagents/explore-1.jsonl"),
            concat!(
                r#"{"type":"assistant","uuid":"s1","parentUuid":null,"timestamp":"2026-10-05T09:10:02Z","sessionId":"cc-live","message":{"id":"m_sub","role":"assistant","content":[{"type":"text","text":"Sub done"}]}}"#,
                "\n"
            )
            .as_bytes(),
        )
        .unwrap();
        let mut meta = Map::new();
        meta.insert("agentType".to_owned(), json!("Explore"));
        write_atomic(
            &shared_projects.join("cc-live/subagents/explore-1.meta.json"),
            &serde_json::to_vec(&meta).unwrap(),
        )
        .unwrap();

        // Superseded & orphaned files must NEVER be treated as live sessions.
        write_atomic(
            &shared_projects.join("cc-old.jsonl.superseded-12345"),
            live_jsonl.as_bytes(),
        )
        .unwrap();
        write_atomic(
            &shared_projects.join("cc-dead.jsonl.orphaned-999"),
            live_jsonl.as_bytes(),
        )
        .unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path.join("shared/projects"), work_root.join("projects"))
            .unwrap();
        #[cfg(not(unix))]
        fs::create_dir_all(work_root.join("projects")).unwrap();

        let env = EnvSnapshot::empty()
            .with_var("HOME", dir.path.to_string_lossy().into_owned())
            .with_var(
                ENV_AGENT_SHIM_HOME,
                shim_home.to_string_lossy().into_owned(),
            )
            .with_var(ENV_AGENT_SHIM_IDENTITY_ID, "work");
        let clock: Arc<dyn agent_session_store::ClockPort> =
            Arc::new(FixedClockPort::new(1_700_000_000));
        let ctx = AdapterContext::with_ports(
            Arc::new(OsStoragePort),
            Arc::new(OsLockBackupPort::new(dir.path.join("state"), clock.clone())),
            Arc::new(OsIdentityPort::from_env_snapshot(env)),
            clock,
        );

        let adapter = ClaudeCodeAdapter;
        let discovered = adapter.discover(&[], &ctx).unwrap();
        #[cfg(unix)]
        {
            assert_eq!(discovered.len(), 1);
            assert_eq!(discovered[0].native_session_id, "cc-live");
            assert_eq!(discovered[0].identity_id.as_deref(), Some("work"));
            let decoded = adapter.read(&discovered[0].path, &ctx).unwrap();
            assert_eq!(decoded.session.entries.len(), 2);
            assert_eq!(decoded.session.streams.len(), 2);
        }

        // Write into Pi through AdapterRegistry and verify dirty-journal gate refuses crashed state.
        let registry = AdapterRegistry::with_builtins();
        let pi_target = dir.path.join("pi/pi-out.jsonl");
        let mut opts = AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Pi));
        opts.lower_options.tunnel_policy = TunnelPolicy::Force;
        let pi_session = adapter.read(&live_path, &ctx).unwrap().session;
        let res = registry
            .write(
                &HarnessName::Builtin(BuiltinHarness::Pi),
                &pi_session,
                &pi_target,
                &opts,
                &ctx,
            )
            .unwrap();
        assert_eq!(res.fidelity_report.mode, Some(FidelityMode::Tunneled));
        assert!(pi_target.exists());

        // Inject unfinalized dirty journal (`Snapshotted`) targeting `pi_target` -> next write must refuse!
        let _dirty = ctx
            .lock_backup
            .create_backup(BackupRequest::new(
                "dirty-crash",
                Some(1),
                vec![BackupTargetSpec {
                    harness: "pi".to_owned(),
                    original_path: pi_target.clone(),
                }],
                false,
            ))
            .unwrap();
        let blocked = registry
            .write(
                &HarnessName::Builtin(BuiltinHarness::Pi),
                &pi_session,
                &pi_target,
                &opts,
                &ctx,
            )
            .unwrap_err();
        assert_eq!(blocked.kind, ErrorKind::IntegrityMismatchError);
    }

    #[test]
    fn custom_adapter_plugin_registers_and_round_trips() {
        struct MockCustomAdapter;

        impl CustomAdapter for MockCustomAdapter {
            fn harness(&self) -> HarnessName {
                HarnessName::parse("x-demo").unwrap()
            }

            fn discover(
                &self,
                roots: &[PathBuf],
                _ctx: &AdapterContext,
            ) -> Result<Vec<DiscoveredSession>, Error> {
                Ok(roots
                    .iter()
                    .map(|p| DiscoveredSession {
                        harness: self.harness(),
                        native_session_id: "demo-1".to_owned(),
                        path: p.clone(),
                        identity_id: None,
                        updated_at_unix_secs: None,
                        size_bytes: None,
                        is_compressed: false,
                    })
                    .collect())
            }

            fn read(
                &self,
                target: &Path,
                ctx: &AdapterContext,
            ) -> Result<CodecDecodeOutput, Error> {
                let raw = ctx
                    .storage
                    .read_bytes_bounded(target, ctx.limits.max_decompressed_bytes)?;
                let session: agent_session_schema::AgentSession = serde_json::from_slice(&raw)
                    .map_err(|e| Error::codec("DEMO_DECODE", e.to_string()))?;
                Ok(CodecDecodeOutput {
                    session,
                    incomplete_tail: None,
                })
            }

            fn write(
                &self,
                session: &agent_session_schema::AgentSession,
                target: &Path,
                opts: &AdapterWriteOptions,
                ctx: &AdapterContext,
            ) -> Result<AdapterWriteOutcome, Error> {
                let bytes = serde_json::to_vec_pretty(session)
                    .map_err(|e| Error::codec("DEMO_ENCODE", e.to_string()))?;
                let report = agent_session_schema::FidelityReport {
                    source_harness: Some(self.harness()),
                    target_harness: Some(self.harness()),
                    lossless: true,
                    mode: Some(FidelityMode::SameHarness),
                    degradations: Vec::new(),
                };
                commit_atomic_files(
                    &session.session.id,
                    &self.harness(),
                    None,
                    &[(target.to_path_buf(), bytes)],
                    opts,
                    report,
                    ctx,
                )
            }
        }

        let mut reg = AdapterRegistry::with_builtins();
        reg.register_custom(Arc::new(MockCustomAdapter));
        let h = HarnessName::parse("x-demo").unwrap();
        assert!(reg.get(&h).is_some());
        let dir = TempDir::new("custom-adapter");
        let ctx = AdapterContext::os_default(dir.path.join("state"));
        let found = reg
            .discover_all(
                &std::collections::BTreeMap::from([(h.clone(), vec![dir.path.join("s.json")])]),
                &ctx,
            )
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].harness, h);
    }

    #[test]
    fn agy_pb_brain_annotations_and_transcript_full_round_trip() {
        use agent_session_codecs::{AgyBrainArtifact, AgyNativeBundle, AgyStepRecord, decode_agy};
        use agent_session_schema::SessionEntry;

        let dir = TempDir::new("agy-adapter");
        let ctx = AdapterContext::os_default(dir.path.join("state"));
        let adapter = AgyAdapter;

        let step0_wire = vec![0x08, 0x00, 0x12, 0x03, b'a', b'g', b'y'];
        let bundle = AgyNativeBundle {
            conversation_id: Some("conv-42".to_owned()),
            cwd: Some("/workspace/demo".to_owned()),
            surface: Some("cli".to_owned()),
            raw_summary_protobuf: Some(vec![0x08, 0x00]),
            annotation_title_pbtxt: Some("title: \"AGY Test\"".to_owned()),
            has_truncated_mirror: true,
            steps: vec![AgyStepRecord {
                step_index: 0,
                native_id: Some("0".to_owned()),
                step_type: "USER_INPUT".to_owned(),
                timestamp: Some("2026-12-01T10:00:00Z".to_owned()),
                raw_protobuf: step0_wire.clone(),
                payload: Some(
                    json!({ "text": "truncated input" })
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                transcript_full_override: Some(json!("untruncated input")),
                ..Default::default()
            }],
            brain_artifacts: vec![AgyBrainArtifact {
                id: "art-plan".to_owned(),
                relative_path: "brain/conv-42/implementation_plan.md".to_owned(),
                artifact_type: Some("ARTIFACT_TYPE_IMPLEMENTATION_PLAN".to_owned()),
                content: "# Plan\nRun checks.".to_owned(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let decoded_in = decode_agy(&bundle, &ctx.limits).unwrap();
        let pb_target = dir.path.join("app_data/conversations/conv-42.pb");
        let opts = AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Agy));
        let outcome = adapter
            .write(&decoded_in.session, &pb_target, &opts, &ctx)
            .unwrap();
        assert!(outcome.backup_id.is_some());

        let discovered = adapter
            .discover(&[dir.path.join("app_data")], &ctx)
            .unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(discovered[0].native_session_id, "conv-42");

        let read_back = adapter.read(&pb_target, &ctx).unwrap();
        assert_eq!(
            read_back
                .session
                .harness_state
                .as_ref()
                .unwrap()
                .agy
                .as_ref()
                .unwrap()
                .annotation_title_pbtxt
                .as_deref(),
            Some("title: \"AGY Test\"")
        );
        assert_eq!(
            read_back.session.entries[0]
                .base()
                .annotations
                .as_ref()
                .unwrap()
                .get("resolved_from_transcript_full"),
            Some(&json!(true))
        );
        if let SessionEntry::UserMessage(u) = &read_back.session.entries[0] {
            let txt = match &u.content[0] {
                agent_session_schema::ContentBlock::Text(t) => t.text.as_str(),
                _ => "",
            };
            assert_eq!(txt, "untruncated input");
        } else {
            panic!("expected UserMessage");
        }
        assert!(
            read_back
                .session
                .artifacts
                .as_ref()
                .unwrap()
                .iter()
                .any(|a| a.kind == "brain_markdown")
        );
    }

    #[test]
    fn t3code_and_kilo_sqlite_wal_adapters_round_trip() {
        use agent_session_codecs::{
            KiloNativeBundle, T3CodeNativeBundle, decode_kilo, decode_t3code,
        };

        let dir = TempDir::new("t3-kilo-sqlite");
        let ctx = AdapterContext::os_default(dir.path.join("state"));

        // T3 Code transactional WAL round-trip + _provider_threads deduplication.
        let t3_bundle = T3CodeNativeBundle {
            thread_id: Some("thr_wal_1".to_owned()),
            cwd: Some("/repo".to_owned()),
            db_schema_version: Some(149),
            provider_threads: vec![
                json!({ "provider": "codex", "provider_thread_id": "pt-1", "status": "running" })
                    .as_object()
                    .unwrap()
                    .clone(),
                json!({ "provider": "codex", "provider_thread_id": "pt-1", "status": "idle" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            messages: vec![
                json!({ "id": "m1", "role": "user", "text": "Verify WAL", "sequence": 1, "timestamp": "2026-12-01T00:00:00Z" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            ..Default::default()
        };
        let t3_session = decode_t3code(&t3_bundle, &ctx.limits).unwrap().session;
        let t3_db = dir.path.join("t3/statev2.sqlite");
        let t3_adapter = T3CodeAdapter;
        t3_adapter
            .write(
                &t3_session,
                &t3_db,
                &AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::T3Code)),
                &ctx,
            )
            .unwrap();
        let t3_found = t3_adapter.discover(&[dir.path.join("t3")], &ctx).unwrap();
        assert_eq!(t3_found.len(), 1);
        assert_eq!(t3_found[0].native_session_id, "thr_wal_1");
        let t3_read = t3_adapter.read(&t3_db, &ctx).unwrap();
        assert_eq!(
            t3_read
                .session
                .session
                .provider_bindings
                .as_ref()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(t3_read.session.entries.len(), 1);

        // Kilo V1+V2 dual-write SQLite WAL round-trip.
        let kilo_bundle = KiloNativeBundle {
            db_channel: Some("kilo.db".to_owned()),
            native_session_id: Some("ses_wal_1".to_owned()),
            cwd: Some("/billing".to_owned()),
            v1_messages: vec![
                json!({ "id": "m1", "timestamp": "2026-12-12T10:00:00Z", "data": { "role": "user", "text": "Pay" } })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            v2_events: vec![
                json!({ "id": "e1", "message_id": "m1", "type": "user", "timestamp": "2026-12-12T10:00:00Z" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            todos: vec![
                json!({ "id": "td1", "status": "approved", "content": "Ship" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            ..Default::default()
        };
        let kilo_session = decode_kilo(&kilo_bundle, &ctx.limits).unwrap().session;
        let kilo_db = dir.path.join("kilo/kilo.db");
        let kilo_adapter = KiloAdapter;
        kilo_adapter
            .write(
                &kilo_session,
                &kilo_db,
                &AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Kilo)),
                &ctx,
            )
            .unwrap();
        let kilo_read = kilo_adapter.read(&kilo_db, &ctx).unwrap();
        assert_eq!(kilo_read.session.entries.len(), 2);
        assert_eq!(
            kilo_read
                .session
                .harness_state
                .as_ref()
                .unwrap()
                .kilo
                .as_ref()
                .unwrap()
                .raw_events
                .as_ref()
                .unwrap()
                .len(),
            1
        );
    }

    #[test]
    fn strix_db_coordinator_and_destructive_compaction_reset_simulation() {
        use agent_session_codecs::{StrixMessageRow, StrixNativeBundle, decode_strix};
        use agent_session_schema::NativeRowId;

        let dir = TempDir::new("strix-adapter");
        let ctx = AdapterContext::os_default(dir.path.join("state"));
        let adapter = StrixAdapter;

        let run_dir = dir.path.join("strix/run-1");
        let db_path = run_dir.join("agents.db");

        let mut parent_of = std::collections::BTreeMap::new();
        parent_of.insert("agent-root".to_owned(), None);
        parent_of.insert("agent-child".to_owned(), Some("agent-root".to_owned()));
        let bundle_v1 = StrixNativeBundle {
            run_name: Some("run-1".to_owned()),
            cwd: Some("/target".to_owned()),
            coordinator_snapshot: Some(agent_session_schema::StrixCoordinatorSnapshot {
                parent_of: Some(parent_of.clone()),
                ..Default::default()
            }),
            agent_messages: vec![
                StrixMessageRow {
                    id: 1,
                    agent_id: "agent-root".to_owned(),
                    seq: 0,
                    role: "user".to_owned(),
                    content: json!("Scan"),
                    timestamp: Some("2026-12-10T10:00:00Z".to_owned()),
                    native_type: Some("message:user".to_owned()),
                    raw: None,
                },
                StrixMessageRow {
                    id: 2,
                    agent_id: "agent-child".to_owned(),
                    seq: 1,
                    role: "assistant".to_owned(),
                    content: json!("Scanning"),
                    timestamp: Some("2026-12-10T10:01:00Z".to_owned()),
                    native_type: Some("message:assistant".to_owned()),
                    raw: None,
                },
            ],
            approval_history_path_hash: Some("hash1".to_owned()),
            approval_history: vec![
                json!({ "id": "a1", "action": "caido_proxy_replay", "allow": true, "scope": "once" })
                    .as_object()
                    .unwrap()
                    .clone(),
            ],
            vulnerabilities_json: Some(json!([{"id": "STR-1"}])),
            ..Default::default()
        };

        let sess_v1 = decode_strix(&bundle_v1, &ctx.limits).unwrap().session;
        adapter
            .write(
                &sess_v1,
                &db_path,
                &AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Strix)),
                &ctx,
            )
            .unwrap();

        let discovered = adapter.discover(&[dir.path.join("strix")], &ctx).unwrap();
        assert_eq!(discovered.len(), 1);
        let read_v1 = adapter.read(&db_path, &ctx).unwrap();
        assert_eq!(read_v1.session.streams.len(), 2);
        assert_eq!(read_v1.session.entries.len(), 3);

        let (cnt1, fid1, hash1) = read_strix_fingerprint(&db_path).unwrap();
        assert_eq!(cnt1, 2);
        assert_eq!(fid1, Some(NativeRowId::Integer(1)));
        assert!(hash1.is_some());

        // Simulate Strix in-place destructive compaction rewriting row ID 10 -> fingerprint mutates!
        let bundle_reset = StrixNativeBundle {
            run_name: Some("run-1".to_owned()),
            cwd: Some("/target".to_owned()),
            coordinator_snapshot: Some(agent_session_schema::StrixCoordinatorSnapshot {
                parent_of: Some(parent_of),
                ..Default::default()
            }),
            agent_messages: vec![StrixMessageRow {
                id: 10,
                agent_id: "agent-root".to_owned(),
                seq: 0,
                role: "system".to_owned(),
                content: json!("<conversation-checkpoint>Compacted</conversation-checkpoint>"),
                timestamp: Some("2026-12-10T10:10:00Z".to_owned()),
                native_type: Some("conversation_checkpoint".to_owned()),
                raw: None,
            }],
            ..Default::default()
        };
        let sess_reset = decode_strix(&bundle_reset, &ctx.limits).unwrap().session;
        adapter
            .write(
                &sess_reset,
                &db_path,
                &AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Strix)),
                &ctx,
            )
            .unwrap();

        let (cnt2, fid2, hash2) = read_strix_fingerprint(&db_path).unwrap();
        assert_eq!(cnt2, 1);
        assert_eq!(fid2, Some(NativeRowId::Integer(10)));
        assert_ne!(hash2, hash1);

        // Verify rollback restores original v1 pre-compaction SQLite DB!
        let backups = ctx.lock_backup.list_backups(None).unwrap();
        assert!(!backups.is_empty());
        let latest_bid = &backups.last().unwrap().backup_id;
        ctx.lock_backup.rollback_backup(latest_bid, true).unwrap();
        let (cnt_restored, fid_restored, hash_restored) = read_strix_fingerprint(&db_path).unwrap();
        assert_eq!(cnt_restored, cnt1);
        assert_eq!(fid_restored, fid1);
        assert_eq!(hash_restored, hash1);
    }
}
