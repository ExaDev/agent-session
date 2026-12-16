//! OS implementations of [`StoragePort`] and [`LockBackupPort`] providing atomic persistence,
//! transactional rollback journals (`Pending -> Snapshotted -> Committed/Failed -> RolledBack`),
//! dirty-journal crash-recovery gating, checksum verification, and bounded retention pruning.

use crate::atomic::{read_file_bounded, read_zstd_bounded, sha256_bytes_hex, write_atomic};
use crate::lock::acquire_advisory_lock;
use crate::ports::{
    BackupRecord, BackupRequest, BackupRetentionPolicy, BackupTargetRecord, BackupVerification,
    ClockPort, JournalState, LockBackupPort, LockGuard, StoragePort, select_prune_candidates,
};
use agent_session_schema::{Error, ErrorKind, ResourceLimits};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};

/// Standard OS filesystem implementation of [`StoragePort`].
#[derive(Debug, Clone, Default)]
pub struct OsStoragePort;

impl StoragePort for OsStoragePort {
    fn read_bytes_bounded(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, Error> {
        read_file_bounded(path, max_bytes)
    }

    fn read_zstd_bounded(&self, path: &Path, limits: &ResourceLimits) -> Result<Vec<u8>, Error> {
        read_zstd_bounded(path, limits)
    }

    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        write_atomic(path, bytes)
    }

    fn exists(&self, path: &Path) -> bool {
        path.exists()
    }

    fn metadata_len_mtime(&self, path: &Path) -> Result<(u64, u64), Error> {
        let meta = fs::metadata(path).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "FILE_STAT_FAILED",
                format!("failed reading metadata for '{}': {err}", path.display()),
            )
        })?;
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs());
        Ok((meta.len(), mtime))
    }

    fn read_dir_entries(&self, dir: &Path) -> Result<Vec<PathBuf>, Error> {
        let rd = fs::read_dir(dir).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "READ_DIR_FAILED",
                format!("failed reading directory '{}': {err}", dir.display()),
            )
        })?;
        let mut entries = Vec::new();
        for item in rd {
            let entry = item.map_err(|err| {
                Error::new(
                    ErrorKind::IoError,
                    "READ_DIR_ENTRY_FAILED",
                    format!("failed reading entry in '{}': {err}", dir.display()),
                )
            })?;
            entries.push(entry.path());
        }
        entries.sort();
        Ok(entries)
    }

    fn create_dir_all(&self, dir: &Path) -> Result<(), Error> {
        fs::create_dir_all(dir).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "CREATE_DIR_FAILED",
                format!("failed creating directory '{}': {err}", dir.display()),
            )
        })
    }

    fn remove_file(&self, path: &Path) -> Result<(), Error> {
        match fs::remove_file(path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(Error::new(
                ErrorKind::IoError,
                "REMOVE_FILE_FAILED",
                format!("failed removing '{}': {err}", path.display()),
            )),
        }
    }
}

/// On-disk transactional backup/rollback journal and advisory locker under `<state_root>`.
#[derive(Clone)]
pub struct OsLockBackupPort {
    state_root: PathBuf,
    clock: Arc<dyn ClockPort>,
    seq: Arc<AtomicU64>,
}

impl std::fmt::Debug for OsLockBackupPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OsLockBackupPort")
            .field("state_root", &self.state_root)
            .finish()
    }
}

impl OsLockBackupPort {
    /// Creates an [`OsLockBackupPort`] persisting locks and backups beneath `state_root`.
    #[must_use]
    pub fn new(state_root: impl Into<PathBuf>, clock: Arc<dyn ClockPort>) -> Self {
        Self {
            state_root: state_root.into(),
            clock,
            seq: Arc::new(AtomicU64::new(1)),
        }
    }

    /// Root directory containing `locks/` and `backups/`.
    #[must_use]
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    fn locks_dir(&self) -> PathBuf {
        self.state_root.join("locks")
    }

    fn backups_dir(&self) -> PathBuf {
        self.state_root.join("backups")
    }

    fn backup_dir(&self, backup_id: &str) -> PathBuf {
        self.backups_dir().join(backup_id)
    }

    fn journal_path(&self, backup_id: &str) -> PathBuf {
        self.backup_dir(backup_id).join("journal.json")
    }

    fn save_journal(&self, record: &BackupRecord) -> Result<(), Error> {
        let json = serde_json::to_vec_pretty(record).map_err(|err| {
            Error::codec(
                "JOURNAL_SERIALIZE_FAILED",
                format!("failed serializing rollback journal: {err}"),
            )
        })?;
        write_atomic(&self.journal_path(&record.backup_id), &json)
    }

    fn load_journal(&self, backup_id: &str) -> Result<BackupRecord, Error> {
        let path = self.journal_path(backup_id);
        let bytes = fs::read(&path).map_err(|err| {
            Error::validation(
                "BACKUP_NOT_FOUND",
                format!("failed reading backup journal '{}': {err}", path.display()),
            )
        })?;
        serde_json::from_slice(&bytes).map_err(|err| {
            Error::integrity(
                "BACKUP_JOURNAL_CORRUPT",
                format!("corrupted rollback journal '{}': {err}", path.display()),
            )
        })
    }

    fn load_all_journals(&self) -> Result<Vec<BackupRecord>, Error> {
        let dir = self.backups_dir();
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let entries = fs::read_dir(&dir).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "BACKUPS_READ_DIR_FAILED",
                format!("failed listing backups '{}': {err}", dir.display()),
            )
        })?;
        let mut records = Vec::new();
        for entry in entries {
            let entry = entry.map_err(|err| {
                Error::new(
                    ErrorKind::IoError,
                    "BACKUPS_ENTRY_FAILED",
                    format!("failed reading backup entry in '{}': {err}", dir.display()),
                )
            })?;
            let journal_file = entry.path().join("journal.json");
            if !journal_file.exists() {
                continue;
            }
            let bytes = fs::read(&journal_file).map_err(|err| {
                Error::new(
                    ErrorKind::IoError,
                    "JOURNAL_READ_FAILED",
                    format!("failed reading '{}': {err}", journal_file.display()),
                )
            })?;
            let rec: BackupRecord = serde_json::from_slice(&bytes).map_err(|err| {
                Error::integrity(
                    "BACKUP_JOURNAL_CORRUPT",
                    format!(
                        "corrupted rollback journal '{}': {err}",
                        journal_file.display()
                    ),
                )
            })?;
            records.push(rec);
        }
        records.sort_by(|a, b| {
            a.created_at_secs
                .cmp(&b.created_at_secs)
                .then_with(|| a.backup_id.cmp(&b.backup_id))
        });
        Ok(records)
    }

    fn next_backup_id(&self) -> String {
        let millis = self.clock.now_unix_millis();
        let pid = std::process::id();
        let seq = self.seq.fetch_add(1, Ordering::Relaxed);
        format!("bkp-{millis:013}-{pid}-{seq:04}")
    }
}

impl LockBackupPort for OsLockBackupPort {
    fn acquire_lock(
        &self,
        session_id: &str,
        target_path: &Path,
        max_wait: Duration,
    ) -> Result<Box<dyn LockGuard>, Error> {
        let guard = acquire_advisory_lock(&self.locks_dir(), session_id, target_path, max_wait)?;
        Ok(Box::new(guard))
    }

    fn check_dirty_journals(&self, overlapping_paths: &[PathBuf]) -> Result<(), Error> {
        for rec in self.load_all_journals()? {
            if rec.state != JournalState::Snapshotted {
                continue;
            }
            let intersects = overlapping_paths.is_empty()
                || rec
                    .targets
                    .iter()
                    .any(|t| overlapping_paths.iter().any(|p| p == &t.original_path));
            if intersects {
                return Err(Error::integrity(
                    "DIRTY_ROLLBACK_JOURNAL",
                    format!(
                        "unfinalized snapshotted journal '{}' blocks mutation until rolled back or reconciled",
                        rec.backup_id
                    ),
                ));
            }
        }
        Ok(())
    }

    fn create_backup(&self, req: BackupRequest) -> Result<BackupRecord, Error> {
        let paths: Vec<PathBuf> = req
            .targets
            .iter()
            .map(|t| t.original_path.clone())
            .collect();
        self.check_dirty_journals(&paths)?;

        let backup_id = self.next_backup_id();
        let dir = self.backup_dir(&backup_id);
        fs::create_dir_all(dir.join("files")).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "BACKUP_DIR_CREATE_FAILED",
                format!("failed creating backup dir '{}': {err}", dir.display()),
            )
        })?;

        let mut rec = BackupRecord {
            backup_id: backup_id.clone(),
            session_id: req.session_id,
            state: JournalState::Pending,
            created_at_secs: self.clock.now_unix_secs(),
            created_at: self.clock.now_rfc3339(),
            watermark_seq: req.watermark_seq,
            manual: req.manual,
            targets: Vec::with_capacity(req.targets.len()),
        };
        self.save_journal(&rec)?;

        let mut target_records = Vec::with_capacity(req.targets.len());
        for (idx, t) in req.targets.into_iter().enumerate() {
            if t.original_path.exists() {
                let bytes = fs::read(&t.original_path).map_err(|err| {
                    Error::new(
                        ErrorKind::IoError,
                        "BACKUP_SOURCE_READ_FAILED",
                        format!("failed snapshotting '{}': {err}", t.original_path.display()),
                    )
                })?;
                let sha = sha256_bytes_hex(&bytes);
                let size_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                let rel = format!("files/{idx}.bin");
                write_atomic(&dir.join(&rel), &bytes)?;
                target_records.push(BackupTargetRecord {
                    harness: t.harness,
                    original_path: t.original_path,
                    existed_before: true,
                    size_bytes,
                    pre_mutation_sha256: Some(sha),
                    post_mutation_sha256: None,
                    snapshot_rel_path: Some(rel),
                });
            } else {
                target_records.push(BackupTargetRecord {
                    harness: t.harness,
                    original_path: t.original_path,
                    existed_before: false,
                    size_bytes: 0,
                    pre_mutation_sha256: None,
                    post_mutation_sha256: None,
                    snapshot_rel_path: None,
                });
            }
        }

        rec.targets = target_records;
        rec.state = JournalState::Snapshotted;
        self.save_journal(&rec)?;
        Ok(rec)
    }

    fn mark_committed(
        &self,
        backup_id: &str,
        post_hashes: &BTreeMap<PathBuf, String>,
    ) -> Result<(), Error> {
        let mut rec = self.load_journal(backup_id)?;
        for target in &mut rec.targets {
            if let Some(hash) = post_hashes.get(&target.original_path) {
                target.post_mutation_sha256 = Some(hash.clone());
            }
        }
        rec.state = JournalState::Committed;
        self.save_journal(&rec)
    }

    fn mark_failed(&self, backup_id: &str) -> Result<(), Error> {
        let mut rec = self.load_journal(backup_id)?;
        rec.state = JournalState::Failed;
        self.save_journal(&rec)
    }

    fn rollback_backup(&self, backup_id: &str, force: bool) -> Result<BackupRecord, Error> {
        let mut rec = self.load_journal(backup_id)?;
        let dir = self.backup_dir(backup_id);

        if !force && rec.state == JournalState::Committed {
            for target in &rec.targets {
                let current_hash = if target.original_path.exists() {
                    let bytes = fs::read(&target.original_path).map_err(|err| {
                        Error::new(
                            ErrorKind::IoError,
                            "ROLLBACK_TARGET_STAT_FAILED",
                            format!(
                                "failed reading current target '{}': {err}",
                                target.original_path.display()
                            ),
                        )
                    })?;
                    Some(sha256_bytes_hex(&bytes))
                } else {
                    None
                };
                let matches_post = target.post_mutation_sha256.is_some()
                    && current_hash == target.post_mutation_sha256;
                let matches_pre = current_hash == target.pre_mutation_sha256;
                if !matches_post && !matches_pre {
                    return Err(Error::conflict(
                        "ROLLBACK_EXTERNAL_DRIFT",
                        format!(
                            "target '{}' changed externally after backup '{backup_id}' (pass force=true to overwrite)",
                            target.original_path.display()
                        ),
                    ));
                }
            }
        }

        // Verify all snapshot checksums before modifying any target path.
        let mut verified_blobs: Vec<(&BackupTargetRecord, Option<Vec<u8>>)> =
            Vec::with_capacity(rec.targets.len());
        for target in &rec.targets {
            if !target.existed_before {
                verified_blobs.push((target, None));
                continue;
            }
            let rel = target.snapshot_rel_path.as_deref().ok_or_else(|| {
                Error::integrity(
                    "BACKUP_SNAPSHOT_MISSING",
                    format!(
                        "snapshot path missing for '{}'",
                        target.original_path.display()
                    ),
                )
            })?;
            let bytes = fs::read(dir.join(rel)).map_err(|err| {
                Error::integrity(
                    "BACKUP_SNAPSHOT_MISSING",
                    format!("failed reading snapshot '{rel}': {err}"),
                )
            })?;
            if target
                .pre_mutation_sha256
                .as_deref()
                .is_some_and(|exp| sha256_bytes_hex(&bytes) != exp)
            {
                return Err(Error::integrity(
                    "BACKUP_CHECKSUM_MISMATCH",
                    format!(
                        "snapshot checksum mismatch for '{}' in backup '{backup_id}'",
                        target.original_path.display()
                    ),
                ));
            }
            verified_blobs.push((target, Some(bytes)));
        }

        for (target, maybe_bytes) in verified_blobs {
            match maybe_bytes {
                Some(bytes) => write_atomic(&target.original_path, &bytes)?,
                None => {
                    if target.original_path.exists() {
                        fs::remove_file(&target.original_path).map_err(|err| {
                            Error::new(
                                ErrorKind::IoError,
                                "ROLLBACK_REMOVE_FAILED",
                                format!(
                                    "failed removing newly created target '{}': {err}",
                                    target.original_path.display()
                                ),
                            )
                        })?;
                    }
                }
            }
        }

        rec.state = JournalState::RolledBack;
        self.save_journal(&rec)?;
        Ok(rec)
    }

    fn verify_backup(&self, backup_id: &str) -> Result<BackupVerification, Error> {
        let rec = self.load_journal(backup_id)?;
        let dir = self.backup_dir(backup_id);
        let mut intact = true;
        for target in &rec.targets {
            if !target.existed_before {
                continue;
            }
            let Some(rel) = target.snapshot_rel_path.as_deref() else {
                intact = false;
                break;
            };
            let Ok(bytes) = fs::read(dir.join(rel)) else {
                intact = false;
                break;
            };
            if target
                .pre_mutation_sha256
                .as_deref()
                .is_some_and(|exp| sha256_bytes_hex(&bytes) != exp)
            {
                intact = false;
                break;
            }
        }
        Ok(BackupVerification {
            backup_id: rec.backup_id,
            state: rec.state,
            verified_targets: rec.targets.len(),
            intact,
        })
    }

    fn list_backups(&self, session_id: Option<&str>) -> Result<Vec<BackupRecord>, Error> {
        let mut list = self.load_all_journals()?;
        if let Some(id) = session_id {
            list.retain(|rec| rec.session_id == id);
        }
        Ok(list)
    }

    fn prune_backups(
        &self,
        policy: &BackupRetentionPolicy,
        now_unix_secs: u64,
    ) -> Result<Vec<String>, Error> {
        let records = self.load_all_journals()?;
        let victims = select_prune_candidates(&records, policy, now_unix_secs);
        for id in &victims {
            let dir = self.backup_dir(id);
            if dir.exists() {
                fs::remove_dir_all(&dir).map_err(|err| {
                    Error::new(
                        ErrorKind::IoError,
                        "BACKUP_PRUNE_FAILED",
                        format!("failed removing pruned backup '{}': {err}", dir.display()),
                    )
                })?;
            }
        }
        Ok(victims)
    }
}
