//! Tier-2 native OS discovery, filesystem/zstd/SQLite WAL adapters, transactional backup
//! orchestration, `agent-shim` identity isolation, and [`CustomAdapter`] plugin registration.

#![forbid(unsafe_code)]

pub mod claude_code;
pub mod codex;
pub mod pi;
pub mod traits;

pub use claude_code::ClaudeCodeAdapter;
pub use codex::CodexAdapter;
pub use pi::PiAdapter;
pub use traits::{
    AdapterContext, AdapterRegistry, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter,
    DiscoveredSession, HarnessAdapter, commit_atomic_files,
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
}
