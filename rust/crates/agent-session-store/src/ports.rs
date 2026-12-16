//! Injectable Tier-2 host ports (`StoragePort`, `LockBackupPort`, `IdentityPort`, `ClockPort`)
//! paired with deterministic in-memory implementations for simulation and sans-I/O testing.

use crate::atomic::sha256_bytes_hex;
use agent_session_schema::{Error, ErrorKind, ResourceLimits};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// RAII handle representing an acquired exclusive advisory lock.
pub trait LockGuard: Send + Sync {}

impl<T: Send + Sync + ?Sized> LockGuard for Box<T> where T: LockGuard {}

/// Wall-clock and monotonic timestamp port (`Send + Sync + 'static`).
pub trait ClockPort: Send + Sync + 'static {
    /// Current UNIX epoch timestamp in whole seconds.
    fn now_unix_secs(&self) -> u64;

    /// Current UNIX epoch timestamp in milliseconds.
    fn now_unix_millis(&self) -> u64;

    /// Current UTC timestamp formatted according to RFC 3339 (`YYYY-MM-DDTHH:MM:SSZ`).
    fn now_rfc3339(&self) -> String {
        format_unix_secs_rfc3339(self.now_unix_secs())
    }
}

/// Converts UNIX epoch seconds into an exact UTC RFC 3339 timestamp string (`YYYY-MM-DDTHH:MM:SSZ`).
#[must_use]
pub fn format_unix_secs_rfc3339(unix_secs: u64) -> String {
    let secs_of_day = unix_secs % 86_400;
    let hour = secs_of_day / 3_600;
    let minute = (secs_of_day % 3_600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil-from-days algorithm over u64/i64 epoch days.
    let days = i64::try_from(unix_secs / 86_400).unwrap_or(0);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(month <= 2);

    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Real OS system wall-clock implementation of [`ClockPort`].
#[derive(Debug, Clone, Default)]
pub struct SystemClockPort;

impl ClockPort for SystemClockPort {
    fn now_unix_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
    }

    fn now_unix_millis(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
    }
}

/// Deterministic mock clock returning a controllable UNIX epoch timestamp.
#[derive(Debug, Clone)]
pub struct FixedClockPort {
    unix_secs: Arc<AtomicU64>,
}

impl FixedClockPort {
    /// Creates a deterministic clock initialized to `unix_secs`.
    #[must_use]
    pub fn new(unix_secs: u64) -> Self {
        Self {
            unix_secs: Arc::new(AtomicU64::new(unix_secs)),
        }
    }

    /// Advances the deterministic clock by `delta_secs`.
    pub fn advance(&self, delta_secs: u64) {
        self.unix_secs.fetch_add(delta_secs, Ordering::Relaxed);
    }

    /// Sets the deterministic clock explicitly to `unix_secs`.
    pub fn set(&self, unix_secs: u64) {
        self.unix_secs.store(unix_secs, Ordering::Relaxed);
    }
}

impl ClockPort for FixedClockPort {
    fn now_unix_secs(&self) -> u64 {
        self.unix_secs.load(Ordering::Relaxed)
    }

    fn now_unix_millis(&self) -> u64 {
        self.now_unix_secs().saturating_mul(1_000)
    }
}

/// Abstract filesystem / stream / compressed-file persistence port (`Send + Sync + 'static`).
pub trait StoragePort: Send + Sync + 'static {
    /// Reads raw bytes up to `max_bytes`, failing with [`ErrorKind::ResourceLimitExceeded`] if larger.
    fn read_bytes_bounded(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, Error>;

    /// Decompresses a `.zst` payload enforcing [`ResourceLimits::max_decompressed_bytes`].
    fn read_zstd_bounded(&self, path: &Path, limits: &ResourceLimits) -> Result<Vec<u8>, Error>;

    /// Atomically writes `bytes` to `path` (`temp + sync + rename` semantics).
    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<(), Error>;

    /// Returns `true` if `path` exists.
    fn exists(&self, path: &Path) -> bool;

    /// Returns `(byte_length, mtime_unix_secs)` for `path`.
    fn metadata_len_mtime(&self, path: &Path) -> Result<(u64, u64), Error>;

    /// Lists direct children of directory `dir`.
    fn read_dir_entries(&self, dir: &Path) -> Result<Vec<PathBuf>, Error>;

    /// Recursively ensures `dir` exists.
    fn create_dir_all(&self, dir: &Path) -> Result<(), Error>;

    /// Removes `path` if present (no-op or `IoError` matching OS behavior).
    fn remove_file(&self, path: &Path) -> Result<(), Error>;
}

type FileMap = BTreeMap<PathBuf, (Vec<u8>, u64)>;

/// Deterministic in-memory filesystem implementation of [`StoragePort`] for tests and simulation.
#[derive(Debug, Clone, Default)]
pub struct InMemoryStoragePort {
    files: Arc<RwLock<FileMap>>,
}

impl InMemoryStoragePort {
    /// Creates an empty [`InMemoryStoragePort`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Seeds or overwrites `path` in memory with `bytes` and timestamp `mtime_secs`.
    pub fn seed_file(&self, path: impl Into<PathBuf>, bytes: Vec<u8>, mtime_secs: u64) {
        if let Ok(mut guard) = self.files.write() {
            guard.insert(path.into(), (bytes, mtime_secs));
        }
    }

    /// Reads an exact snapshot of `path` from memory if present.
    #[must_use]
    pub fn get_file(&self, path: &Path) -> Option<Vec<u8>> {
        self.files
            .read()
            .ok()
            .and_then(|g| g.get(path).map(|(b, _)| b.clone()))
    }
}

impl StoragePort for InMemoryStoragePort {
    fn read_bytes_bounded(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, Error> {
        let guard = self.files.read().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_STORE_LOCK_POISONED",
                format!("in-memory storage lock poisoned: {err}"),
            )
        })?;
        let Some((bytes, _)) = guard.get(path) else {
            return Err(Error::new(
                ErrorKind::IoError,
                "FILE_NOT_FOUND",
                format!("path '{}' not found in InMemoryStoragePort", path.display()),
            ));
        };
        if bytes.len() > max_bytes {
            return Err(Error::resource_limit(
                "MAX_READ_BYTES_EXCEEDED",
                format!(
                    "path '{}' size ({} bytes) exceeds limit ({max_bytes} bytes)",
                    path.display(),
                    bytes.len()
                ),
            ));
        }
        Ok(bytes.clone())
    }

    fn read_zstd_bounded(&self, path: &Path, limits: &ResourceLimits) -> Result<Vec<u8>, Error> {
        let compressed = self.read_bytes_bounded(path, usize::MAX)?;
        let decoder = zstd::stream::read::Decoder::new(compressed.as_slice()).map_err(|err| {
            Error::codec(
                "ZSTD_DECODER_INIT_FAILED",
                format!("invalid zstd stream in '{}': {err}", path.display()),
            )
        })?;
        let cap = u64::try_from(limits.max_decompressed_bytes)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        let mut out = Vec::new();
        decoder.take(cap).read_to_end(&mut out).map_err(|err| {
            Error::codec(
                "ZSTD_DECODE_FAILED",
                format!("failed decompressing '{}': {err}", path.display()),
            )
        })?;
        if out.len() > limits.max_decompressed_bytes {
            return Err(Error::resource_limit(
                "MAX_DECOMPRESSED_BYTES_EXCEEDED",
                format!(
                    "decompressed payload of '{}' exceeded max_decompressed_bytes ({} bytes)",
                    path.display(),
                    limits.max_decompressed_bytes
                ),
            ));
        }
        Ok(out)
    }

    fn write_atomic(&self, path: &Path, bytes: &[u8]) -> Result<(), Error> {
        let mut guard = self.files.write().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_STORE_LOCK_POISONED",
                format!("in-memory storage lock poisoned: {err}"),
            )
        })?;
        let next_mtime = guard.get(path).map_or(1, |(_, m)| m.saturating_add(1));
        guard.insert(path.to_path_buf(), (bytes.to_vec(), next_mtime));
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.files.read().is_ok_and(|g| {
            if g.contains_key(path) {
                return true;
            }
            g.keys().any(|p| p.starts_with(path))
        })
    }

    fn metadata_len_mtime(&self, path: &Path) -> Result<(u64, u64), Error> {
        let guard = self.files.read().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_STORE_LOCK_POISONED",
                format!("in-memory storage lock poisoned: {err}"),
            )
        })?;
        let Some((bytes, mtime)) = guard.get(path) else {
            return Err(Error::new(
                ErrorKind::IoError,
                "FILE_NOT_FOUND",
                format!("path '{}' not found in InMemoryStoragePort", path.display()),
            ));
        };
        Ok((u64::try_from(bytes.len()).unwrap_or(u64::MAX), *mtime))
    }

    fn read_dir_entries(&self, dir: &Path) -> Result<Vec<PathBuf>, Error> {
        let guard = self.files.read().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_STORE_LOCK_POISONED",
                format!("in-memory storage lock poisoned: {err}"),
            )
        })?;
        let mut children = BTreeSet::new();
        for key in guard.keys() {
            if let Ok(rel) = key.strip_prefix(dir)
                && let Some(first) = rel.components().next()
            {
                children.insert(dir.join(first.as_os_str()));
            }
        }
        Ok(children.into_iter().collect())
    }

    fn create_dir_all(&self, _dir: &Path) -> Result<(), Error> {
        Ok(())
    }

    fn remove_file(&self, path: &Path) -> Result<(), Error> {
        let mut guard = self.files.write().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_STORE_LOCK_POISONED",
                format!("in-memory storage lock poisoned: {err}"),
            )
        })?;
        guard.remove(path);
        Ok(())
    }
}

/// Transactional state machine governing a pre-mutation backup bundle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum JournalState {
    /// Journal header initialized before copying target bytes.
    Pending,
    /// Pre-mutation copies written & checksummed; mutation in flight.
    Snapshotted,
    /// Target mutations committed durably.
    Committed,
    /// Target mutation failed before commit.
    Failed,
    /// Backup was restored cleanly to pre-mutation bytes.
    RolledBack,
}

/// Target file metadata included in a backup request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupTargetSpec {
    /// Harness identifier owning the native target.
    pub harness: String,
    /// Target path to snapshot prior to mutation.
    pub original_path: PathBuf,
}

/// Caller request parameters passed to [`LockBackupPort::create_backup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BackupRequest {
    /// Canonical session identifier associated with the mutation.
    pub session_id: String,
    /// Canonical entry watermark sequence number prior to mutation.
    pub watermark_seq: Option<u64>,
    /// Native files included in this transactional backup bundle.
    pub targets: Vec<BackupTargetSpec>,
    /// Marks explicit operator backups excluded from automatic retention pruning.
    pub manual: bool,
}

impl BackupRequest {
    /// Creates a [`BackupRequest`] for automatic or manual mutation protection.
    #[must_use]
    pub fn new(
        session_id: impl Into<String>,
        watermark_seq: Option<u64>,
        targets: Vec<BackupTargetSpec>,
        manual: bool,
    ) -> Self {
        Self {
            session_id: session_id.into(),
            watermark_seq,
            targets,
            manual,
        }
    }
}

/// Metadata recorded per snapshotted target inside a backup journal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupTargetRecord {
    /// Harness identifier owning the native target.
    pub harness: String,
    /// Original target file path.
    pub original_path: PathBuf,
    /// True if `original_path` existed prior to the mutation batch.
    pub existed_before: bool,
    /// Size of the snapshotted pre-mutation bytes.
    pub size_bytes: u64,
    /// SHA-256 hex digest of pre-mutation bytes (`None` if newly created file).
    pub pre_mutation_sha256: Option<String>,
    /// Optional SHA-256 hex digest of bytes written at commit time for external-drift checks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_mutation_sha256: Option<String>,
    /// Relative filename within `<backup_id>/files/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot_rel_path: Option<String>,
}

/// Persistent rollback journal record stored under `<state_root>/backups/<backup_id>/`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupRecord {
    /// Unique backup identifier.
    pub backup_id: String,
    /// Canonical session identifier.
    pub session_id: String,
    /// Current transactional journal lifecycle state.
    pub state: JournalState,
    /// Creation timestamp (UNIX seconds).
    pub created_at_secs: u64,
    /// Creation timestamp (RFC 3339).
    pub created_at: String,
    /// Canonical entry sequence watermark prior to mutation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark_seq: Option<u64>,
    /// True if created manually outside sync (protected from auto-pruning).
    pub manual: bool,
    /// Recorded target snapshot descriptors.
    pub targets: Vec<BackupTargetRecord>,
}

impl BackupRecord {
    /// Total snapshot byte footprint recorded by this backup bundle.
    #[must_use]
    pub fn total_bytes(&self) -> u64 {
        self.targets.iter().map(|t| t.size_bytes).sum()
    }
}

/// Result returned by [`LockBackupPort::verify_backup`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupVerification {
    /// Backup identifier inspected.
    pub backup_id: String,
    /// Current journal state.
    pub state: JournalState,
    /// Number of snapshot targets verified cleanly.
    pub verified_targets: usize,
    /// True if every recorded snapshot matches its SHA-256 checksum.
    pub intact: bool,
}

/// Bounded retention configuration governing automatic pruning of finalized backups.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct BackupRetentionPolicy {
    /// Maximum automatic finalized backups retained per canonical session.
    pub max_backups_per_session: Option<usize>,
    /// Maximum age in seconds before automatic finalized backups are pruned.
    pub max_backup_age_secs: Option<u64>,
    /// Maximum aggregate byte size of automatic finalized backups across the store.
    pub max_backup_bytes: Option<u64>,
}

impl Default for BackupRetentionPolicy {
    fn default() -> Self {
        Self {
            max_backups_per_session: Some(16),
            max_backup_age_secs: Some(30 * 86_400),
            max_backup_bytes: Some(256 * 1024 * 1024),
        }
    }
}

impl BackupRetentionPolicy {
    /// Constructs a [`BackupRetentionPolicy`] with explicit limits.
    #[must_use]
    pub const fn new(
        max_backups_per_session: Option<usize>,
        max_backup_age_secs: Option<u64>,
        max_backup_bytes: Option<u64>,
    ) -> Self {
        Self {
            max_backups_per_session,
            max_backup_age_secs,
            max_backup_bytes,
        }
    }
}

/// Advisory locking and transactional backup/rollback journal port (`Send + Sync + 'static`).
pub trait LockBackupPort: Send + Sync + 'static {
    /// Acquires an exclusive advisory lock keyed by `(session_id, target_path)` within `max_wait`.
    fn acquire_lock(
        &self,
        session_id: &str,
        target_path: &Path,
        max_wait: Duration,
    ) -> Result<Box<dyn LockGuard>, Error>;

    /// Executes the Dirty-Journal Crash-Recovery Gate before starting any mutation batch.
    fn check_dirty_journals(&self, overlapping_paths: &[PathBuf]) -> Result<(), Error>;

    /// Captures a checksum-verified pre-mutation snapshot transitioning `Pending` -> `Snapshotted`.
    fn create_backup(&self, req: BackupRequest) -> Result<BackupRecord, Error>;

    /// Finalizes an in-flight backup journal as `Committed`, recording optional post-write hashes.
    fn mark_committed(
        &self,
        backup_id: &str,
        post_hashes: &BTreeMap<PathBuf, String>,
    ) -> Result<(), Error>;

    /// Transitions an in-flight backup journal to `Failed`.
    fn mark_failed(&self, backup_id: &str) -> Result<(), Error>;

    /// Restores checksum-verified snapshot bytes back to their original target paths.
    fn rollback_backup(&self, backup_id: &str, force: bool) -> Result<BackupRecord, Error>;

    /// Verifies snapshot archive integrity without modifying target files.
    fn verify_backup(&self, backup_id: &str) -> Result<BackupVerification, Error>;

    /// Lists recorded backups, optionally filtered by `session_id`.
    fn list_backups(&self, session_id: Option<&str>) -> Result<Vec<BackupRecord>, Error>;

    /// Prunes eligible finalized automatic backups per [`BackupRetentionPolicy`], never pruning
    /// `Pending`/`Snapshotted` journals or `manual: true` backups.
    fn prune_backups(
        &self,
        policy: &BackupRetentionPolicy,
        now_unix_secs: u64,
    ) -> Result<Vec<String>, Error>;
}

type JournalStore = BTreeMap<String, (BackupRecord, BTreeMap<String, Vec<u8>>)>;

/// Deterministic in-memory mock implementing [`LockBackupPort`] over [`InMemoryStoragePort`].
#[derive(Clone)]
pub struct InMemoryLockBackupPort {
    storage: InMemoryStoragePort,
    clock: Arc<dyn ClockPort>,
    active_locks: Arc<Mutex<BTreeSet<String>>>,
    journals: Arc<Mutex<JournalStore>>,
    next_id: Arc<AtomicU64>,
}

impl std::fmt::Debug for InMemoryLockBackupPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InMemoryLockBackupPort")
            .field("storage", &self.storage)
            .finish()
    }
}

struct InMemoryLockGuard {
    key: String,
    active_locks: Arc<Mutex<BTreeSet<String>>>,
}

impl Drop for InMemoryLockGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.active_locks.lock() {
            guard.remove(&self.key);
        }
    }
}

impl LockGuard for InMemoryLockGuard {}

impl InMemoryLockBackupPort {
    /// Creates an in-memory mock lock & backup manager backed by `storage` and `clock`.
    #[must_use]
    pub fn new(storage: InMemoryStoragePort, clock: Arc<dyn ClockPort>) -> Self {
        Self {
            storage,
            clock,
            active_locks: Arc::new(Mutex::new(BTreeSet::new())),
            journals: Arc::new(Mutex::new(BTreeMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
        }
    }

    fn lock_key(session_id: &str, target_path: &Path) -> String {
        let joined = format!("{session_id}\0{}", target_path.display());
        sha256_bytes_hex(joined.as_bytes())
    }
}

/// Selects backup IDs to evict under [`BackupRetentionPolicy`], strictly preserving
/// `Pending`/`Snapshotted` and `manual == true` entries.
#[must_use]
pub fn select_prune_candidates(
    records: &[BackupRecord],
    policy: &BackupRetentionPolicy,
    now_unix_secs: u64,
) -> Vec<String> {
    let mut eligible: Vec<&BackupRecord> = records
        .iter()
        .filter(|r| {
            !r.manual
                && matches!(
                    r.state,
                    JournalState::Committed | JournalState::RolledBack | JournalState::Failed
                )
        })
        .collect();
    // Sort oldest first; tie-break deterministically by backup_id.
    eligible.sort_by(|a, b| {
        a.created_at_secs
            .cmp(&b.created_at_secs)
            .then_with(|| a.backup_id.cmp(&b.backup_id))
    });

    let mut evicted = BTreeSet::new();
    if let Some(max_age) = policy.max_backup_age_secs {
        for rec in &eligible {
            if now_unix_secs.saturating_sub(rec.created_at_secs) > max_age {
                evicted.insert(rec.backup_id.clone());
            }
        }
    }

    if let Some(max_per_session) = policy.max_backups_per_session {
        let mut by_session: BTreeMap<&str, Vec<&BackupRecord>> = BTreeMap::new();
        for rec in &eligible {
            if !evicted.contains(&rec.backup_id) {
                by_session
                    .entry(rec.session_id.as_str())
                    .or_default()
                    .push(rec);
            }
        }
        for (_, list) in by_session {
            if list.len() > max_per_session {
                let excess = list.len() - max_per_session;
                for rec in list.into_iter().take(excess) {
                    evicted.insert(rec.backup_id.clone());
                }
            }
        }
    }

    if let Some(max_bytes) = policy.max_backup_bytes {
        let mut total_bytes: u64 = eligible
            .iter()
            .filter(|r| !evicted.contains(&r.backup_id))
            .map(|r| r.total_bytes())
            .sum();
        for rec in &eligible {
            if total_bytes <= max_bytes {
                break;
            }
            if evicted.insert(rec.backup_id.clone()) {
                total_bytes = total_bytes.saturating_sub(rec.total_bytes());
            }
        }
    }

    evicted.into_iter().collect()
}

impl LockBackupPort for InMemoryLockBackupPort {
    fn acquire_lock(
        &self,
        session_id: &str,
        target_path: &Path,
        _max_wait: Duration,
    ) -> Result<Box<dyn LockGuard>, Error> {
        let key = Self::lock_key(session_id, target_path);
        let mut guard = self.active_locks.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_LOCK_POISONED",
                format!("lock mutex poisoned: {err}"),
            )
        })?;
        if !guard.insert(key.clone()) {
            return Err(Error::new(
                ErrorKind::LockContentionDeferred,
                "LOCK_CONTENTION_DEFERRED",
                format!(
                    "target '{}' for session '{session_id}' is locked by an active writer",
                    target_path.display()
                ),
            ));
        }
        Ok(Box::new(InMemoryLockGuard {
            key,
            active_locks: Arc::clone(&self.active_locks),
        }))
    }

    fn check_dirty_journals(&self, overlapping_paths: &[PathBuf]) -> Result<(), Error> {
        let guard = self.journals.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_JOURNAL_POISONED",
                format!("journal mutex poisoned: {err}"),
            )
        })?;
        for (rec, _) in guard.values() {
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

        let seq = self.next_id.fetch_add(1, Ordering::Relaxed);
        let backup_id = format!("bkp-{seq:06}");
        let mut blobs = BTreeMap::new();
        let mut records = Vec::with_capacity(req.targets.len());

        for (idx, t) in req.targets.into_iter().enumerate() {
            if let Some(bytes) = self.storage.get_file(&t.original_path) {
                let rel = format!("files/{idx}.bin");
                let sha = sha256_bytes_hex(&bytes);
                let size_bytes = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
                blobs.insert(rel.clone(), bytes);
                records.push(BackupTargetRecord {
                    harness: t.harness,
                    original_path: t.original_path,
                    existed_before: true,
                    size_bytes,
                    pre_mutation_sha256: Some(sha),
                    post_mutation_sha256: None,
                    snapshot_rel_path: Some(rel),
                });
            } else {
                records.push(BackupTargetRecord {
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

        let rec = BackupRecord {
            backup_id: backup_id.clone(),
            session_id: req.session_id,
            state: JournalState::Snapshotted,
            created_at_secs: self.clock.now_unix_secs(),
            created_at: self.clock.now_rfc3339(),
            watermark_seq: req.watermark_seq,
            manual: req.manual,
            targets: records,
        };
        let mut guard = self.journals.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_JOURNAL_POISONED",
                format!("journal mutex poisoned: {err}"),
            )
        })?;
        guard.insert(backup_id, (rec.clone(), blobs));
        Ok(rec)
    }

    fn mark_committed(
        &self,
        backup_id: &str,
        post_hashes: &BTreeMap<PathBuf, String>,
    ) -> Result<(), Error> {
        let mut guard = self.journals.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_JOURNAL_POISONED",
                format!("journal mutex poisoned: {err}"),
            )
        })?;
        let Some((rec, _)) = guard.get_mut(backup_id) else {
            return Err(Error::validation(
                "BACKUP_NOT_FOUND",
                format!("backup '{backup_id}' does not exist"),
            ));
        };
        for target in &mut rec.targets {
            if let Some(hash) = post_hashes.get(&target.original_path) {
                target.post_mutation_sha256 = Some(hash.clone());
            }
        }
        rec.state = JournalState::Committed;
        Ok(())
    }

    fn mark_failed(&self, backup_id: &str) -> Result<(), Error> {
        let mut guard = self.journals.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_JOURNAL_POISONED",
                format!("journal mutex poisoned: {err}"),
            )
        })?;
        let Some((rec, _)) = guard.get_mut(backup_id) else {
            return Err(Error::validation(
                "BACKUP_NOT_FOUND",
                format!("backup '{backup_id}' does not exist"),
            ));
        };
        rec.state = JournalState::Failed;
        Ok(())
    }

    fn rollback_backup(&self, backup_id: &str, force: bool) -> Result<BackupRecord, Error> {
        let mut guard = self.journals.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_JOURNAL_POISONED",
                format!("journal mutex poisoned: {err}"),
            )
        })?;
        let Some((rec, blobs)) = guard.get_mut(backup_id) else {
            return Err(Error::validation(
                "BACKUP_NOT_FOUND",
                format!("backup '{backup_id}' does not exist"),
            ));
        };

        if !force && rec.state == JournalState::Committed {
            for target in &rec.targets {
                let current_hash = self
                    .storage
                    .get_file(&target.original_path)
                    .map(|b| sha256_bytes_hex(&b));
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

        for target in &rec.targets {
            if !target.existed_before {
                self.storage.remove_file(&target.original_path)?;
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
            let bytes = blobs.get(rel).ok_or_else(|| {
                Error::integrity(
                    "BACKUP_SNAPSHOT_MISSING",
                    format!("snapshot bytes '{rel}' missing in backup '{backup_id}'"),
                )
            })?;
            if target
                .pre_mutation_sha256
                .as_deref()
                .is_some_and(|expected| sha256_bytes_hex(bytes) != expected)
            {
                return Err(Error::integrity(
                    "BACKUP_CHECKSUM_MISMATCH",
                    format!(
                        "snapshot bytes corrupted for '{}' in '{backup_id}'",
                        target.original_path.display()
                    ),
                ));
            }
            self.storage.write_atomic(&target.original_path, bytes)?;
        }

        rec.state = JournalState::RolledBack;
        Ok(rec.clone())
    }

    fn verify_backup(&self, backup_id: &str) -> Result<BackupVerification, Error> {
        let guard = self.journals.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_JOURNAL_POISONED",
                format!("journal mutex poisoned: {err}"),
            )
        })?;
        let Some((rec, blobs)) = guard.get(backup_id) else {
            return Err(Error::validation(
                "BACKUP_NOT_FOUND",
                format!("backup '{backup_id}' does not exist"),
            ));
        };
        let mut intact = true;
        for target in &rec.targets {
            if !target.existed_before {
                continue;
            }
            let Some(rel) = target.snapshot_rel_path.as_deref() else {
                intact = false;
                break;
            };
            let Some(bytes) = blobs.get(rel) else {
                intact = false;
                break;
            };
            if target
                .pre_mutation_sha256
                .as_deref()
                .is_some_and(|exp| sha256_bytes_hex(bytes) != exp)
            {
                intact = false;
                break;
            }
        }
        Ok(BackupVerification {
            backup_id: rec.backup_id.clone(),
            state: rec.state,
            verified_targets: rec.targets.len(),
            intact,
        })
    }

    fn list_backups(&self, session_id: Option<&str>) -> Result<Vec<BackupRecord>, Error> {
        let guard = self.journals.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_JOURNAL_POISONED",
                format!("journal mutex poisoned: {err}"),
            )
        })?;
        let list = guard
            .values()
            .filter(|(rec, _)| session_id.is_none_or(|id| rec.session_id == id))
            .map(|(rec, _)| rec.clone())
            .collect();
        Ok(list)
    }

    fn prune_backups(
        &self,
        policy: &BackupRetentionPolicy,
        now_unix_secs: u64,
    ) -> Result<Vec<String>, Error> {
        let mut guard = self.journals.lock().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "MEM_JOURNAL_POISONED",
                format!("journal mutex poisoned: {err}"),
            )
        })?;
        let recs: Vec<BackupRecord> = guard.values().map(|(r, _)| r.clone()).collect();
        let victims = select_prune_candidates(&recs, policy, now_unix_secs);
        for id in &victims {
            guard.remove(id);
        }
        Ok(victims)
    }
}

/// Discovered native `agent-shim` identity profile aligned with `CLAUDE_CONFIG_DIR` invariants.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityProfile {
    /// Identity identifier (for example `work`, `personal`, or `legacy`).
    pub id: String,
    /// State root housing the identity (`.agent-shim` or legacy `.claude-use`).
    pub root_dir: PathBuf,
    /// Exact immutable `CLAUDE_CONFIG_DIR` path holding keychain-bound credentials.
    pub claude_config_dir: PathBuf,
    /// Optional `CLAUDE_CODE_TASK_LIST_ID` partition key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_task_list_id: Option<String>,
    /// True if using legacy `~/.claude-use` in place without relocation.
    pub is_legacy: bool,
}

/// Native session artifact discovered under an [`IdentityProfile`] root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredSessionFile {
    /// Harness identifier (e.g. `claude-code`).
    pub harness: String,
    /// Attributed `agent-shim` identity ID preventing cross-identity contamination.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_id: Option<String>,
    /// Filesystem path to the session log.
    pub path: PathBuf,
    /// True if marked `.superseded-*` or `.orphaned-*` (excluded from live discovery by default).
    pub is_archive: bool,
}

/// Abstract multi-identity discovery and isolation port (`ExaDev/agent-shim` contract).
pub trait IdentityPort: Send + Sync + 'static {
    /// Resolves active profile matching `AGENT_SHIM_IDENTITY_ID` / `CLAUDE_CONFIG_DIR` / state root.
    fn resolve_active_identity(&self) -> Result<Option<IdentityProfile>, Error>;

    /// Lists all configured identity profiles in place without relocating legacy directories.
    fn list_identities(&self) -> Result<Vec<IdentityProfile>, Error>;

    /// Enumerates Claude Code session logs for `profile`, following shared `projects/` symlinks
    /// safely with loop guards and filtering live vs archive (`.superseded-*`/`.orphaned-*`) files.
    fn discover_claude_projects(
        &self,
        profile: &IdentityProfile,
        include_archives: bool,
    ) -> Result<Vec<DiscoveredSessionFile>, Error>;
}

/// Deterministic mock [`IdentityPort`] for testing and simulation.
#[derive(Debug, Clone, Default)]
pub struct StaticIdentityPort {
    active: Option<IdentityProfile>,
    profiles: Vec<IdentityProfile>,
    files_by_id: BTreeMap<String, Vec<DiscoveredSessionFile>>,
}

impl StaticIdentityPort {
    /// Creates an empty [`StaticIdentityPort`].
    #[must_use]
    pub fn new(active: Option<IdentityProfile>, profiles: Vec<IdentityProfile>) -> Self {
        Self {
            active,
            profiles,
            files_by_id: BTreeMap::new(),
        }
    }

    /// Registers mock discovered files for `profile_id`.
    pub fn with_files(
        mut self,
        profile_id: impl Into<String>,
        files: Vec<DiscoveredSessionFile>,
    ) -> Self {
        self.files_by_id.insert(profile_id.into(), files);
        self
    }
}

impl IdentityPort for StaticIdentityPort {
    fn resolve_active_identity(&self) -> Result<Option<IdentityProfile>, Error> {
        Ok(self.active.clone())
    }

    fn list_identities(&self) -> Result<Vec<IdentityProfile>, Error> {
        Ok(self.profiles.clone())
    }

    fn discover_claude_projects(
        &self,
        profile: &IdentityProfile,
        include_archives: bool,
    ) -> Result<Vec<DiscoveredSessionFile>, Error> {
        let mut out = self
            .files_by_id
            .get(&profile.id)
            .cloned()
            .unwrap_or_default();
        if !include_archives {
            out.retain(|f| !f.is_archive);
        }
        Ok(out)
    }
}
