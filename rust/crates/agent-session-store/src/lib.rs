//! Tier-2 native storage, advisory locking, SQLite WAL transaction helpers, bounded
//! zstd decompression, transactional backup/rollback journals with dirty-journal crash recovery,
//! and in-place `ExaDev/agent-shim` identity isolation.

#![forbid(unsafe_code)]

pub mod atomic;
pub mod backup;
pub mod identity;
pub mod lock;
pub mod ports;
pub mod sqlite;

pub use atomic::{
    compress_zstd, read_file_bounded, read_zstd_bounded, sha256_bytes_hex, write_atomic,
};
pub use backup::{OsLockBackupPort, OsStoragePort};
pub use identity::{
    ENV_AGENT_SHIM_HOME, ENV_AGENT_SHIM_IDENTITY_ID, ENV_CLAUDE_CODE_TASK_LIST_ID,
    ENV_CLAUDE_CONFIG_DIR, EnvSnapshot, OsIdentityPort, is_archived_session_filename,
};
pub use lock::{AdvisoryLockGuard, acquire_advisory_lock};
pub use ports::{
    BackupRecord, BackupRequest, BackupRetentionPolicy, BackupTargetRecord, BackupTargetSpec,
    BackupVerification, ClockPort, DiscoveredSessionFile, FixedClockPort, IdentityPort,
    IdentityProfile, InMemoryLockBackupPort, InMemoryStoragePort, JournalState, LockBackupPort,
    LockGuard, StaticIdentityPort, StoragePort, SystemClockPort, format_unix_secs_rfc3339,
    select_prune_candidates,
};
pub use sqlite::{map_sqlite_error, open_readonly_wal_snapshot, with_write_transaction};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session_schema::{ErrorKind, ResourceLimits};
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static TEMP_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEMP_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "agent-session-store-{label}-{}-{seq}",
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
    fn atomic_write_zstd_cap_and_advisory_lock_contention_work() {
        let dir = TempDir::new("atomic-zstd-lock");
        let file = dir.path.join("nested/log.jsonl");
        let payload = br#"{"kind":"user_message"}"#;
        write_atomic(&file, payload).unwrap();
        assert_eq!(read_file_bounded(&file, 1024).unwrap(), payload);

        let too_small = read_file_bounded(&file, 4).unwrap_err();
        assert_eq!(too_small.kind, ErrorKind::ResourceLimitExceeded);

        // Compress a 4 KiB buffer and assert `max_decompressed_bytes = 512` triggers rejection.
        let big = vec![b'a'; 4096];
        let zst_path = dir.path.join("rollout.jsonl.zst");
        let compressed = compress_zstd(&big, 3).unwrap();
        write_atomic(&zst_path, &compressed).unwrap();

        let mut limits = ResourceLimits::default();
        limits.max_decompressed_bytes = 512;
        let err = read_zstd_bounded(&zst_path, &limits).unwrap_err();
        assert_eq!(err.kind, ErrorKind::ResourceLimitExceeded);
        assert_eq!(err.code, "MAX_DECOMPRESSED_BYTES_EXCEEDED");

        let ok = read_zstd_bounded(&zst_path, &ResourceLimits::default()).unwrap();
        assert_eq!(ok, big);

        // Advisory lock prevents overlapping writer while live guard is held.
        let clock = Arc::new(FixedClockPort::new(1_700_000_000));
        let locker = OsLockBackupPort::new(dir.path.join("state"), clock);
        let guard = locker
            .acquire_lock("sess-1", &file, Duration::from_millis(50))
            .unwrap();
        let contended = locker
            .acquire_lock("sess-1", &file, Duration::from_millis(20))
            .err()
            .expect("second lock on same session+path must defer");
        assert_eq!(contended.kind, ErrorKind::LockContentionDeferred);
        drop(guard);
        let reacquired = locker
            .acquire_lock("sess-1", &file, Duration::from_millis(20))
            .unwrap();
        drop(reacquired);
    }

    #[test]
    fn dirty_journal_gate_drift_detection_rollback_and_retention_pruning() {
        let dir = TempDir::new("backup-journal");
        let clock = Arc::new(FixedClockPort::new(1_700_000_000));
        let backups = OsLockBackupPort::new(dir.path.join("state"), clock.clone());
        let storage = OsStoragePort;

        let target_a = dir.path.join("sessions/a.jsonl");
        let target_b = dir.path.join("sessions/b.jsonl");
        let target_new = dir.path.join("sessions/new.jsonl");
        storage.write_atomic(&target_a, b"original-a\n").unwrap();
        storage.write_atomic(&target_b, b"original-b\n").unwrap();

        // Start a backup transitioning Pending -> Snapshotted and simulate crash mid-mutation.
        let req = BackupRequest::new(
            "sess-crash",
            Some(4),
            vec![
                BackupTargetSpec {
                    harness: "claude-code".to_owned(),
                    original_path: target_a.clone(),
                },
                BackupTargetSpec {
                    harness: "codex".to_owned(),
                    original_path: target_new.clone(),
                },
            ],
            false,
        );
        let rec = backups.create_backup(req).unwrap();
        assert_eq!(rec.state, JournalState::Snapshotted);
        assert!(backups.verify_backup(&rec.backup_id).unwrap().intact);

        // Mutate files mid-crash.
        storage
            .write_atomic(&target_a, b"corrupted-partial-a\n")
            .unwrap();
        storage.write_atomic(&target_new, b"partial-new\n").unwrap();

        // Dirty-journal crash gate blocks overlapping new mutations.
        let blocked = backups
            .check_dirty_journals(std::slice::from_ref(&target_a))
            .unwrap_err();
        assert_eq!(blocked.kind, ErrorKind::IntegrityMismatchError);
        assert_eq!(blocked.code, "DIRTY_ROLLBACK_JOURNAL");

        // Rolling back recovers exact pre-mutation bytes and removes pre-absent files.
        let rolled = backups.rollback_backup(&rec.backup_id, false).unwrap();
        assert_eq!(rolled.state, JournalState::RolledBack);
        assert_eq!(
            storage.read_bytes_bounded(&target_a, 1024).unwrap(),
            b"original-a\n"
        );
        assert!(!target_new.exists());
        backups
            .check_dirty_journals(std::slice::from_ref(&target_a))
            .unwrap();

        // External drift guard refuses rollback unless `force = true`.
        let req2 = BackupRequest::new(
            "sess-drift",
            Some(9),
            vec![BackupTargetSpec {
                harness: "pi".to_owned(),
                original_path: target_b.clone(),
            }],
            false,
        );
        let rec2 = backups.create_backup(req2).unwrap();
        let mutated_b = b"synced-b\n";
        storage.write_atomic(&target_b, mutated_b).unwrap();
        let mut hashes = BTreeMap::new();
        hashes.insert(target_b.clone(), sha256_bytes_hex(mutated_b));
        backups.mark_committed(&rec2.backup_id, &hashes).unwrap();

        // User edits target_b externally afterward.
        storage.write_atomic(&target_b, b"user-edited-b\n").unwrap();
        let drift_err = backups.rollback_backup(&rec2.backup_id, false).unwrap_err();
        assert_eq!(drift_err.kind, ErrorKind::ConflictError);
        assert_eq!(drift_err.code, "ROLLBACK_EXTERNAL_DRIFT");

        // Forced rollback overrides drift cleanly.
        let forced = backups.rollback_backup(&rec2.backup_id, true).unwrap();
        assert_eq!(forced.state, JournalState::RolledBack);
        assert_eq!(
            storage.read_bytes_bounded(&target_b, 1024).unwrap(),
            b"original-b\n"
        );

        // Test BackupRetentionPolicy: keep manual & unfinalized journals untouched while pruning old auto backups.
        clock.advance(10);
        let manual_bkp = backups
            .create_backup(BackupRequest::new(
                "sess-ret",
                None,
                vec![BackupTargetSpec {
                    harness: "pi".to_owned(),
                    original_path: target_a.clone(),
                }],
                true,
            ))
            .unwrap();
        backups
            .mark_committed(&manual_bkp.backup_id, &BTreeMap::new())
            .unwrap();

        clock.advance(10);
        let dirty_bkp = backups
            .create_backup(BackupRequest::new(
                "sess-ret",
                None,
                vec![BackupTargetSpec {
                    harness: "pi".to_owned(),
                    original_path: target_b.clone(),
                }],
                false,
            ))
            .unwrap();

        let policy = BackupRetentionPolicy::new(Some(0), Some(0), None);
        clock.advance(100);
        let pruned = backups
            .prune_backups(&policy, clock.now_unix_secs())
            .unwrap();
        assert!(pruned.contains(&rec.backup_id));
        assert!(pruned.contains(&rec2.backup_id));
        assert!(!pruned.contains(&manual_bkp.backup_id));
        assert!(!pruned.contains(&dirty_bkp.backup_id));
    }

    #[test]
    fn sqlite_wal_snapshot_and_write_transaction_rollback_atomically() {
        let dir = TempDir::new("sqlite-wal");
        let db = dir.path.join("state_5.sqlite");

        // Reading absent DB fails cleanly without creating an empty file.
        let missing = open_readonly_wal_snapshot(&db, Duration::from_millis(50)).unwrap_err();
        assert_eq!(missing.kind, ErrorKind::IoError);
        assert!(!db.exists());

        with_write_transaction(&db, Duration::from_millis(200), |tx| {
            tx.execute_batch("CREATE TABLE rows (id INTEGER PRIMARY KEY, val TEXT NOT NULL);")
                .map_err(|e| map_sqlite_error(e, "ddl"))?;
            tx.execute("INSERT INTO rows (id, val) VALUES (1, 'committed')", [])
                .map_err(|e| map_sqlite_error(e, "insert 1"))?;
            Ok(())
        })
        .unwrap();

        // Failing transaction rolls back row 2 completely.
        let aborted: Result<(), agent_session_schema::Error> =
            with_write_transaction(&db, Duration::from_millis(200), |tx| {
                tx.execute("INSERT INTO rows (id, val) VALUES (2, 'uncommitted')", [])
                    .map_err(|e| map_sqlite_error(e, "insert 2"))?;
                Err(agent_session_schema::Error::conflict(
                    "ABORTED",
                    "simulated abort",
                ))
            });
        assert!(aborted.is_err());

        let ro = open_readonly_wal_snapshot(&db, Duration::from_millis(200)).unwrap();
        let count: i64 = ro
            .query_row("SELECT COUNT(*) FROM rows", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 1);
    }

    #[test]
    fn identity_discovery_isolates_profiles_guards_symlink_loops_and_ignores_archives() {
        let dir = TempDir::new("identity-symlink");
        let work_cfg = dir.path.join(".agent-shim/identities/work");
        let proj = work_cfg.join("projects/repo-alpha");
        let shared = dir.path.join("shared/farm-projects");
        fs::create_dir_all(&proj).unwrap();
        fs::create_dir_all(&shared).unwrap();
        fs::write(proj.join("live-1.jsonl"), b"{}\n").unwrap();
        fs::write(proj.join("live-1.jsonl.superseded-2026"), b"{}\n").unwrap();
        fs::write(shared.join("live-shared.jsonl"), b"{}\n").unwrap();
        fs::write(shared.join("old.orphaned-1.jsonl"), b"{}\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // Share external projects via symlink + inject a self-referential symlink cycle.
            symlink(&shared, work_cfg.join("projects/shared-link")).unwrap();
            symlink(work_cfg.join("projects"), shared.join("cycle-back")).unwrap();
        }

        let env = EnvSnapshot::empty()
            .with_var("HOME", dir.path.to_string_lossy().into_owned())
            .with_var(ENV_AGENT_SHIM_IDENTITY_ID, "work")
            .with_var(
                ENV_CLAUDE_CONFIG_DIR,
                work_cfg.to_string_lossy().into_owned(),
            )
            .with_var(ENV_CLAUDE_CODE_TASK_LIST_ID, "work-tasks");
        let id_port = OsIdentityPort::from_env_snapshot(env);

        let active = id_port.resolve_active_identity().unwrap().unwrap();
        assert_eq!(active.id, "work");
        assert_eq!(active.claude_config_dir, work_cfg);
        assert_eq!(active.claude_task_list_id.as_deref(), Some("work-tasks"));

        let live = id_port.discover_claude_projects(&active, false).unwrap();
        assert!(
            live.iter()
                .all(|f| !f.is_archive && f.identity_id.as_deref() == Some("work"))
        );
        let names: Vec<String> = live
            .iter()
            .filter_map(|f| f.path.file_name()?.to_str().map(str::to_owned))
            .collect();
        assert!(names.contains(&"live-1.jsonl".to_owned()));
        #[cfg(unix)]
        assert!(names.contains(&"live-shared.jsonl".to_owned()));
        assert!(
            !names
                .iter()
                .any(|n| n.contains("superseded") || n.contains("orphaned"))
        );

        let with_archives = id_port.discover_claude_projects(&active, true).unwrap();
        assert!(with_archives.iter().any(|f| f.is_archive));

        // Legacy ~/.claude-use stays in place when ~/.agent-shim is absent.
        let legacy_home = TempDir::new("identity-legacy");
        let legacy_work = legacy_home.path.join(".claude-use/identities/legacy-acct");
        fs::create_dir_all(&legacy_work).unwrap();
        let legacy_port = OsIdentityPort::from_env_snapshot(
            EnvSnapshot::empty()
                .with_var("HOME", legacy_home.path.to_string_lossy().into_owned())
                .with_var(ENV_AGENT_SHIM_IDENTITY_ID, "legacy-acct"),
        );
        let resolved_legacy = legacy_port.resolve_active_identity().unwrap().unwrap();
        assert!(resolved_legacy.is_legacy);
        assert_eq!(resolved_legacy.claude_config_dir, legacy_work);
        assert!(!legacy_home.path.join(".agent-shim").exists());
    }
}
