//! Single-mode bidirectional delta synchronization orchestrator, durable Bidirectional
//! Projection Ledger, Strix destructive-compaction epoch tracking, and cooperative watch events.

#![forbid(unsafe_code)]

pub mod engine;
pub mod events;
pub mod ledger;

pub use engine::{HookSyncTrigger, PeerTarget, SyncOptions, SyncOrchestrator, SyncReport};
pub use events::{CancellationToken, SyncEvent};
pub use ledger::PersistentLedgerStore;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session_adapters::{AdapterContext, AdapterRegistry, AdapterWriteOptions};
    use agent_session_core::ConflictPolicy;
    use agent_session_schema::{
        AgentSession, BuiltinHarness, ContentBlock, EntryBase, EntryOrigin, Error, ErrorKind,
        HarnessName, NativeRowId, ResourceLimits, SessionEntry, SyncCursor, TextBlock,
        UserMessageEntry,
    };
    use agent_session_store::{
        BackupRequest, BackupTargetSpec, ClockPort, InMemoryLockBackupPort, InMemoryStoragePort,
        LockBackupPort, StaticIdentityPort, StoragePort,
    };
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use std::time::Duration;

    const CODEX_EXAMPLE: &str = include_str!("../../../../examples/codex.agent-session.json");
    const STRIX_EXAMPLE: &str = include_str!("../../../../examples/strix.agent-session.json");

    struct FixedClock;
    impl ClockPort for FixedClock {
        fn now_unix_secs(&self) -> u64 {
            1_765_880_000
        }
        fn now_unix_millis(&self) -> u64 {
            1_765_880_000_000
        }
    }

    fn make_mem_ctx() -> (
        AdapterContext,
        InMemoryStoragePort,
        Arc<InMemoryLockBackupPort>,
    ) {
        let storage = InMemoryStoragePort::new();
        let clock: Arc<dyn ClockPort> = Arc::new(FixedClock);
        let lock_backup = Arc::new(InMemoryLockBackupPort::new(storage.clone(), clock.clone()));
        let identity = Arc::new(StaticIdentityPort::default());
        let ctx = AdapterContext::with_ports(
            Arc::new(storage.clone()),
            lock_backup.clone(),
            identity,
            clock,
        );
        (ctx, storage, lock_backup)
    }

    #[test]
    fn three_harness_delta_sync_converges_without_echoes() {
        let (ctx, storage, _lb) = make_mem_ctx();
        let adapters = Arc::new(AdapterRegistry::with_builtins());

        let mut codex_seed: AgentSession = serde_json::from_str(CODEX_EXAMPLE).unwrap();
        codex_seed.entries.truncate(2);
        for stream in &mut codex_seed.streams {
            stream.active_leaf_id = codex_seed.entries.last().map(|e| e.base().id.clone());
        }

        let codex_path = PathBuf::from("/virt/codex/rollout-sync.jsonl");
        let claude_path = PathBuf::from("/virt/claude/projects/proj/sync-ses.jsonl");
        let pi_path = PathBuf::from("/virt/pi/sessions/sync-pi.jsonl");
        let canonical_path = PathBuf::from("/virt/state/canonical.agent-session.json");

        adapters
            .write(
                &HarnessName::Builtin(BuiltinHarness::Codex),
                &codex_seed,
                &codex_path,
                &AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Codex)),
                &ctx,
            )
            .unwrap();

        let peers = vec![
            PeerTarget::new(HarnessName::Builtin(BuiltinHarness::Codex), &codex_path),
            PeerTarget::new(
                HarnessName::Builtin(BuiltinHarness::ClaudeCode),
                &claude_path,
            ),
            PeerTarget::new(HarnessName::Builtin(BuiltinHarness::Pi), &pi_path),
        ];

        let orch = SyncOrchestrator::new(adapters.clone(), ctx.clone(), "/virt/state");
        let cancel = CancellationToken::new();

        // Pass 1: Codex -> Canonical -> Claude Code & Pi.
        let r1 = orch
            .sync_once(
                Some(&canonical_path),
                None,
                &peers,
                &SyncOptions::default(),
                &cancel,
            )
            .unwrap();
        assert!(!r1.plan_noop);
        assert_eq!(r1.ingested_entries, codex_seed.entries.len());
        assert!(
            r1.projected_targets
                .contains(&HarnessName::Builtin(BuiltinHarness::ClaudeCode))
        );
        assert!(
            r1.projected_targets
                .contains(&HarnessName::Builtin(BuiltinHarness::Pi))
        );
        assert!(storage.exists(&claude_path));
        assert!(storage.exists(&pi_path));

        let claude_bytes_1 = storage.get_file(&claude_path).unwrap();
        let pi_bytes_1 = storage.get_file(&pi_path).unwrap();

        // Pass 2 & Pass 3: Re-sync immediately; ProjectionLedger suppresses all echoes and emits no writes.
        let r2 = orch
            .sync_once(
                Some(&canonical_path),
                None,
                &peers,
                &SyncOptions::default(),
                &cancel,
            )
            .unwrap();
        assert!(r2.plan_noop);
        assert_eq!(r2.ingested_entries, 0);
        assert!(r2.projected_targets.is_empty());
        assert_eq!(storage.get_file(&claude_path).unwrap(), claude_bytes_1);
        assert_eq!(storage.get_file(&pi_path).unwrap(), pi_bytes_1);

        let r3 = orch
            .sync_once(
                Some(&canonical_path),
                None,
                &peers,
                &SyncOptions::default(),
                &cancel,
            )
            .unwrap();
        assert!(r3.plan_noop);
        assert_eq!(r3.ingested_entries, 0);
    }

    #[test]
    fn concurrent_divergence_branches_or_refuses_strict_linear() {
        let (ctx, _storage, _lb) = make_mem_ctx();
        let adapters = Arc::new(AdapterRegistry::with_builtins());

        let base_doc: AgentSession = serde_json::from_str(CODEX_EXAMPLE).unwrap();
        let mut session_a = base_doc.clone();
        session_a.entries.truncate(1);
        let shared_id = session_a.entries[0].base().id.clone();
        let shared_stream = session_a.entries[0].base().stream_id.clone();

        let mut session_b = session_a.clone();

        // Both Codex and Pi append different turns anchored on `shared_id`.
        session_a
            .entries
            .push(SessionEntry::UserMessage(UserMessageEntry {
                base: EntryBase {
                    id: "fork-turn-codex".to_owned(),
                    stream_id: shared_stream.clone(),
                    seq: 1,
                    parent_id: Some(shared_id.clone()),
                    logical_parent_id: None,
                    timestamp: "2026-12-16T12:00:01Z".to_owned(),
                    completed_at: None,
                    origin: EntryOrigin {
                        harness: HarnessName::Builtin(BuiltinHarness::Codex),
                        native_id: Some("codex-turn-x".to_owned()),
                        native_type: Some("event_msg".to_owned()),
                        native_stream_id: None,
                        native_seq: Some(1),
                        raw: None,
                        raw_protobuf_b64: None,
                        extra_fields: None,
                    },
                    annotations: None,
                },
                content: vec![ContentBlock::Text(TextBlock {
                    text: "codex divergent prompt".to_owned(),
                    synthetic: None,
                    ignored: None,
                })],
                source: None,
                delivery: None,
                prompt_id: None,
                xml_envelope: None,
                attachments: None,
            }));

        session_b
            .entries
            .push(SessionEntry::UserMessage(UserMessageEntry {
                base: EntryBase {
                    id: "fork-turn-pi".to_owned(),
                    stream_id: shared_stream,
                    seq: 1,
                    parent_id: Some(shared_id),
                    logical_parent_id: None,
                    timestamp: "2026-12-16T12:00:02Z".to_owned(),
                    completed_at: None,
                    origin: EntryOrigin {
                        harness: HarnessName::Builtin(BuiltinHarness::Pi),
                        native_id: Some("pi-turn-y".to_owned()),
                        native_type: Some("message".to_owned()),
                        native_stream_id: None,
                        native_seq: Some(1),
                        raw: None,
                        raw_protobuf_b64: None,
                        extra_fields: None,
                    },
                    annotations: None,
                },
                content: vec![ContentBlock::Text(TextBlock {
                    text: "pi divergent prompt".to_owned(),
                    synthetic: None,
                    ignored: None,
                })],
                source: None,
                delivery: None,
                prompt_id: None,
                xml_envelope: None,
                attachments: None,
            }));

        let codex_path = PathBuf::from("/virt/div/codex.jsonl");
        let pi_path = PathBuf::from("/virt/div/pi.jsonl");
        adapters
            .write(
                &HarnessName::Builtin(BuiltinHarness::Codex),
                &session_a,
                &codex_path,
                &AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Codex)),
                &ctx,
            )
            .unwrap();
        adapters
            .write(
                &HarnessName::Builtin(BuiltinHarness::Pi),
                &session_b,
                &pi_path,
                &AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Pi)),
                &ctx,
            )
            .unwrap();

        let mut initial = base_doc;
        initial.entries.truncate(1);
        let peers = vec![
            PeerTarget::new(HarnessName::Builtin(BuiltinHarness::Codex), &codex_path),
            PeerTarget::new(HarnessName::Builtin(BuiltinHarness::Pi), &pi_path),
        ];

        let orch = SyncOrchestrator::new(adapters, ctx, "/virt/div-state");
        let cancel = CancellationToken::new();

        let strict_opts = SyncOptions {
            conflict_policy: ConflictPolicy::StrictLinear,
            ..Default::default()
        };
        let err = orch
            .sync_once(None, Some(&initial), &peers, &strict_opts, &cancel)
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::ConflictError);

        let report = orch
            .sync_once(
                None,
                Some(&initial),
                &peers,
                &SyncOptions::default(),
                &cancel,
            )
            .unwrap();
        assert!(
            report
                .events
                .iter()
                .any(|e| matches!(e, SyncEvent::ConflictBranched { .. }))
        );
        assert!(report.canonical_session.streams.len() >= 2);
    }

    #[test]
    fn strix_compaction_epoch_and_dirty_journal_gate_and_rollback_work() {
        // Test Strix compaction epoch bump via SyncOrchestrator + CustomAdapter on memory ports.
        struct MemStrixMockAdapter(Arc<std::sync::Mutex<(u64, String)>>);
        impl agent_session_adapters::CustomAdapter for MemStrixMockAdapter {
            fn harness(&self) -> HarnessName {
                HarnessName::Builtin(BuiltinHarness::Strix)
            }
            fn discover(
                &self,
                _roots: &[PathBuf],
                _ctx: &AdapterContext,
            ) -> Result<Vec<agent_session_adapters::DiscoveredSession>, Error> {
                Ok(Vec::new())
            }
            fn read(
                &self,
                _target: &Path,
                _ctx: &AdapterContext,
            ) -> Result<agent_session_codecs::CodecDecodeOutput, Error> {
                let mut doc: AgentSession = serde_json::from_str(STRIX_EXAMPLE).unwrap();
                let guard = self.0.lock().unwrap();
                let cursors = doc.session.sync_cursors.get_or_insert_with(BTreeMap::new);
                cursors.insert(
                    HarnessName::Builtin(BuiltinHarness::Strix),
                    SyncCursor {
                        native_row_count: Some(guard.0),
                        native_first_row_id: Some(NativeRowId::Integer(1)),
                        native_first_row_hash: Some(guard.1.clone()),
                        compaction_epoch: Some(1),
                        ..Default::default()
                    },
                );
                Ok(agent_session_codecs::CodecDecodeOutput {
                    session: doc,
                    incomplete_tail: None,
                })
            }
            fn write(
                &self,
                _session: &AgentSession,
                target: &Path,
                _opts: &AdapterWriteOptions,
                _ctx: &AdapterContext,
            ) -> Result<agent_session_adapters::AdapterWriteOutcome, Error> {
                Ok(agent_session_adapters::AdapterWriteOutcome {
                    target_paths: vec![target.to_path_buf()],
                    backup_id: None,
                    fidelity_report: agent_session_schema::FidelityReport {
                        source_harness: Some(HarnessName::Builtin(BuiltinHarness::Strix)),
                        target_harness: Some(HarnessName::Builtin(BuiltinHarness::Strix)),
                        lossless: true,
                        mode: None,
                        degradations: Vec::new(),
                    },
                    dry_run: false,
                })
            }
        }

        let (ctx, _storage, lock_backup) = make_mem_ctx();
        // Force a snapshotted strix state against a smaller row count (3 < 10) and changed hash.
        let mock_state = Arc::new(std::sync::Mutex::new((3u64, "new-hash-bbb".to_owned())));
        let mut reg = AdapterRegistry::with_builtins();
        reg.register(Arc::new(MemStrixMockAdapter(mock_state)));

        let mut canonical: AgentSession = serde_json::from_str(STRIX_EXAMPLE).unwrap();
        let initial_len = canonical.entries.len();
        canonical
            .session
            .sync_cursors
            .get_or_insert_with(BTreeMap::new)
            .insert(
                HarnessName::Builtin(BuiltinHarness::Strix),
                SyncCursor {
                    native_row_count: Some(10),
                    native_first_row_id: Some(NativeRowId::Integer(1)),
                    native_first_row_hash: Some("old-hash-aaa".to_owned()),
                    compaction_epoch: Some(1),
                    ..Default::default()
                },
            );
        let strix_path = PathBuf::from("/virt/strix/agents.db");
        ctx.storage
            .write_atomic(&strix_path, b"sqlite-stub")
            .unwrap();
        let peers = vec![PeerTarget::new(
            HarnessName::Builtin(BuiltinHarness::Strix),
            &strix_path,
        )];

        let orch = SyncOrchestrator::new(Arc::new(reg), ctx.clone(), "/virt/strix-state");
        let report = orch
            .sync_once(
                None,
                Some(&canonical),
                &peers,
                &SyncOptions::default(),
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(report.events.iter().any(|e| matches!(
            e,
            SyncEvent::CompactionEpochAdvanced {
                previous_epoch: 1,
                new_epoch: 2,
                ..
            }
        )));
        // Pre-compaction history preserved alongside appended compaction entry.
        assert!(report.canonical_session.entries.len() > initial_len);

        // Unfinalized dirty backup blocks subsequent overlapping mutation with IntegrityMismatchError.
        let dirty = lock_backup
            .create_backup(BackupRequest::new(
                &canonical.session.id,
                None,
                vec![BackupTargetSpec {
                    harness: "strix".to_owned(),
                    original_path: strix_path,
                }],
                false,
            ))
            .unwrap();
        assert_eq!(dirty.state, agent_session_store::JournalState::Snapshotted);
        let err_dirty = orch
            .sync_once(
                None,
                Some(&canonical),
                &peers,
                &SyncOptions::default(),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert_eq!(err_dirty.kind, ErrorKind::IntegrityMismatchError);
    }

    #[test]
    fn multi_target_write_failure_rolls_back_earlier_peer_and_respects_contention_and_cancel() {
        // Storage wrapper that injects an I/O write failure on the Pi path while letting Claude succeed first.
        #[derive(Clone)]
        struct FailOnPiStorage {
            inner: InMemoryStoragePort,
            fail_suffix: &'static str,
            writes: Arc<AtomicUsize>,
        }
        impl StoragePort for FailOnPiStorage {
            fn read_bytes_bounded(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, Error> {
                self.inner.read_bytes_bounded(path, max_bytes)
            }
            fn read_zstd_bounded(
                &self,
                path: &Path,
                limits: &ResourceLimits,
            ) -> Result<Vec<u8>, Error> {
                self.inner.read_zstd_bounded(path, limits)
            }
            fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
                self.writes.fetch_add(1, Ordering::Relaxed);
                if path.to_string_lossy().ends_with(self.fail_suffix) {
                    return Err(Error::new(
                        ErrorKind::IoError,
                        "INJECTED_WRITE_FAILURE",
                        "simulated target disk error",
                    ));
                }
                self.inner.write_atomic(path, bytes)
            }
            fn exists(&self, path: &Path) -> bool {
                self.inner.exists(path)
            }
            fn metadata_len_mtime(&self, path: &Path) -> Result<(u64, u64), Error> {
                self.inner.metadata_len_mtime(path)
            }
            fn read_dir_entries(&self, dir: &Path) -> Result<Vec<PathBuf>, Error> {
                self.inner.read_dir_entries(dir)
            }
            fn create_dir_all(&self, dir: &Path) -> Result<(), Error> {
                self.inner.create_dir_all(dir)
            }
            fn remove_file(&self, path: &Path) -> Result<(), Error> {
                self.inner.remove_file(path)
            }
        }

        let inner_storage = InMemoryStoragePort::new();
        let clock: Arc<dyn ClockPort> = Arc::new(FixedClock);
        let lock_backup = Arc::new(InMemoryLockBackupPort::new(
            inner_storage.clone(),
            clock.clone(),
        ));
        let storage_port: Arc<dyn StoragePort> = Arc::new(FailOnPiStorage {
            inner: inner_storage.clone(),
            fail_suffix: "fail-pi.jsonl",
            writes: Arc::new(AtomicUsize::new(0)),
        });
        let ctx = AdapterContext::with_ports(
            storage_port,
            lock_backup.clone(),
            Arc::new(StaticIdentityPort::default()),
            clock,
        );
        let adapters = Arc::new(AdapterRegistry::with_builtins());

        let mut codex_seed: AgentSession = serde_json::from_str(CODEX_EXAMPLE).unwrap();
        codex_seed.entries.truncate(1);
        let codex_path = PathBuf::from("/virt/rb/codex.jsonl");
        let claude_path = PathBuf::from("/virt/rb/claude.jsonl");
        let pi_path = PathBuf::from("/virt/rb/fail-pi.jsonl");

        // Pre-seed Claude file with known marker bytes so rollback restores exact pre-mutation contents.
        let claude_orig = b"{\"type\":\"user\",\"uuid\":\"pre-1\",\"parentUuid\":null,\"timestamp\":\"2026-12-01T00:00:00Z\",\"sessionId\":\"c1\",\"cwd\":\"/app\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"text\",\"text\":\"before rollback\"}]}}\n";
        inner_storage
            .write_atomic(&claude_path, claude_orig)
            .unwrap();
        adapters
            .write(
                &HarnessName::Builtin(BuiltinHarness::Codex),
                &codex_seed,
                &codex_path,
                &AdapterWriteOptions::new(HarnessName::Builtin(BuiltinHarness::Codex)),
                &ctx,
            )
            .unwrap();

        let peers = vec![
            PeerTarget::new(HarnessName::Builtin(BuiltinHarness::Codex), &codex_path),
            PeerTarget::new(
                HarnessName::Builtin(BuiltinHarness::ClaudeCode),
                &claude_path,
            ),
            PeerTarget::new(HarnessName::Builtin(BuiltinHarness::Pi), &pi_path),
        ];

        let mut initial = codex_seed;
        initial.entries.clear();
        let orch = SyncOrchestrator::new(adapters, ctx, "/virt/rb-state");
        let err = orch
            .sync_once(
                None,
                Some(&initial),
                &peers,
                &SyncOptions::default(),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert_eq!(err.kind, ErrorKind::IoError);
        // Claude Code file MUST be rolled back to exact original bytes after Pi target failed!
        assert_eq!(inner_storage.get_file(&claude_path).unwrap(), claude_orig);

        // Test lock contention behavior: strict sync_once returns LockContentionDeferred error,
        // while sync_hook_event defers cleanly with SyncEvent::Deferred.
        let held = lock_backup
            .acquire_lock(&initial.session.id, &codex_path, Duration::from_millis(10))
            .unwrap();
        let err_lock = orch
            .sync_once(
                None,
                Some(&initial),
                &peers,
                &SyncOptions::default(),
                &CancellationToken::new(),
            )
            .unwrap_err();
        assert_eq!(err_lock.kind, ErrorKind::LockContentionDeferred);

        let hook_rep = orch
            .sync_hook_event(
                None,
                Some(&initial),
                &peers,
                &HookSyncTrigger::new("Stop", HarnessName::Builtin(BuiltinHarness::Codex)),
                &CancellationToken::new(),
            )
            .unwrap();
        assert!(hook_rep.deferred);
        assert!(
            hook_rep
                .events
                .iter()
                .any(|e| matches!(e, SyncEvent::Deferred { .. }))
        );
        drop(held);

        // Test cooperative watch cancellation stops cleanly with zero signal handlers.
        let cancel = CancellationToken::new();
        cancel.cancel();
        let cycles = orch
            .watch_sessions(
                None,
                &peers[..1],
                &SyncOptions::default(),
                Duration::from_millis(5),
                Some(5),
                &cancel,
                |_| {},
            )
            .unwrap();
        assert_eq!(cycles, 0);
    }
}
