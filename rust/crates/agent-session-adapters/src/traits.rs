//! Core adapter traits (`CustomAdapter`), execution context, registry, loop-guarded discovery,
//! and transactional atomic commit orchestration gated by `check_dirty_journals`.

use agent_session_codecs::CodecDecodeOutput;
use agent_session_core::LowerOptions;
use agent_session_schema::{
    AgentSession, Error, ErrorKind, ExtensionRegistry, FidelityReport, HarnessName, ResourceLimits,
};
use agent_session_store::{
    BackupRequest, BackupRetentionPolicy, BackupTargetSpec, ClockPort, IdentityPort,
    LockBackupPort, LockGuard, OsIdentityPort, OsLockBackupPort, OsStoragePort, StoragePort,
    SystemClockPort, is_archived_session_filename, sha256_bytes_hex, with_write_transaction,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

/// Runtime dependency container supplied to built-in and custom harness adapters.
#[derive(Clone)]
pub struct AdapterContext {
    /// Filesystem persistence port.
    pub storage: Arc<dyn StoragePort>,
    /// Advisory locking, dirty-journal recovery, and transactional backup port.
    pub lock_backup: Arc<dyn LockBackupPort>,
    /// `ExaDev/agent-shim` multi-identity discovery and isolation port.
    pub identity: Arc<dyn IdentityPort>,
    /// Deterministic/OS timestamp clock port.
    pub clock: Arc<dyn ClockPort>,
    /// Bounded parsing, frame size, nesting depth, and zstd inflation limits.
    pub limits: ResourceLimits,
    /// Offline schema/manifest extension registry.
    pub registry: ExtensionRegistry,
    /// Bounded automatic backup pruning policy.
    pub retention_policy: BackupRetentionPolicy,
}

impl AdapterContext {
    /// Constructs a live OS-backed [`AdapterContext`] storing backup journals under `state_root`.
    #[must_use]
    pub fn os_default(state_root: impl Into<PathBuf>) -> Self {
        let clock: Arc<dyn ClockPort> = Arc::new(SystemClockPort);
        Self {
            storage: Arc::new(OsStoragePort),
            lock_backup: Arc::new(OsLockBackupPort::new(state_root, clock.clone())),
            identity: Arc::new(OsIdentityPort::from_os_env()),
            clock,
            limits: ResourceLimits::default(),
            registry: ExtensionRegistry::new(),
            retention_policy: BackupRetentionPolicy::default(),
        }
    }

    /// Constructs a custom [`AdapterContext`] using caller-provided ports (for deterministic tests/simulation).
    #[must_use]
    pub fn with_ports(
        storage: Arc<dyn StoragePort>,
        lock_backup: Arc<dyn LockBackupPort>,
        identity: Arc<dyn IdentityPort>,
        clock: Arc<dyn ClockPort>,
    ) -> Self {
        Self {
            storage,
            lock_backup,
            identity,
            clock,
            limits: ResourceLimits::default(),
            registry: ExtensionRegistry::new(),
            retention_policy: BackupRetentionPolicy::default(),
        }
    }
}

/// Discovered native session artifact returned by adapter discovery passes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveredSession {
    /// Originating harness identifier.
    pub harness: HarnessName,
    /// Harness-native thread/session/run identifier.
    pub native_session_id: String,
    /// Primary session log file or SQLite DB path.
    pub path: PathBuf,
    /// Optional `agent-shim` identity ID owning this artifact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity_id: Option<String>,
    /// Last modification time in whole UNIX seconds if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_unix_secs: Option<u64>,
    /// Primary artifact byte size if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    /// True if stored compressed on disk (e.g. Codex `.jsonl.zst`).
    pub is_compressed: bool,
}

/// Options governing native adapter write/projection commits.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct AdapterWriteOptions {
    /// Lowering, tunneling, and strict-lossless policies applied during encode.
    pub lower_options: LowerOptions,
    /// When `true`, skips creating backups and writing files after executing validation/dirty checks.
    pub dry_run: bool,
    /// Captures pre-mutation checksum-verified backup snapshots prior to writing.
    pub create_backup: bool,
    /// Maximum wait duration when acquiring exclusive advisory file locks.
    pub lock_wait: Duration,
    /// Automatically prunes old finalized backups per `retention_policy` after commit.
    pub prune_backups: bool,
    /// Set by batch orchestrators already holding exclusive locks and a batch backup journal.
    pub externally_coordinated: bool,
}

impl AdapterWriteOptions {
    /// Constructs default safe transactional write options targeting `harness`.
    #[must_use]
    pub fn new(harness: HarnessName) -> Self {
        Self {
            lower_options: LowerOptions::new(harness),
            dry_run: false,
            create_backup: true,
            lock_wait: Duration::from_millis(250),
            prune_backups: true,
            externally_coordinated: false,
        }
    }
}

/// Result returned by [`CustomAdapter::write`] summarizing modified targets, backup ID, and fidelity.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AdapterWriteOutcome {
    /// Target filesystem paths written (or planned when `dry_run == true`).
    pub target_paths: Vec<PathBuf>,
    /// Created backup bundle ID when `create_backup == true` and `!dry_run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_id: Option<String>,
    /// Resulting encoding fidelity and degradation report.
    pub fidelity_report: FidelityReport,
    /// True if no filesystem mutations were executed.
    pub dry_run: bool,
}

/// Extensible native OS discovery/read/write adapter contract (`Send + Sync + 'static`).
pub trait CustomAdapter: Send + Sync + 'static {
    /// Canonical harness name handled by this adapter.
    fn harness(&self) -> HarnessName;

    /// Discovers live native sessions under explicit `roots` (or harness-standard locations when empty).
    fn discover(
        &self,
        roots: &[PathBuf],
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error>;

    /// Reads and decodes native files/DB state at `target` into a canonical [`AgentSession`].
    fn read(&self, target: &Path, ctx: &AdapterContext) -> Result<CodecDecodeOutput, Error>;

    /// Encodes and transactionally writes `session` into harness-native storage at `target`.
    fn write(
        &self,
        session: &AgentSession,
        target: &Path,
        opts: &AdapterWriteOptions,
        ctx: &AdapterContext,
    ) -> Result<AdapterWriteOutcome, Error>;
}

/// Internal marker/supertrait alias matching architecture terminology.
pub trait HarnessAdapter: CustomAdapter {}

impl<T: CustomAdapter + ?Sized> HarnessAdapter for T {}

/// Registry managing built-in harness adapters and user-supplied [`CustomAdapter`] plugins.
#[derive(Default, Clone)]
pub struct AdapterRegistry {
    adapters: BTreeMap<HarnessName, Arc<dyn CustomAdapter>>,
}

impl std::fmt::Debug for AdapterRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let harnesses: Vec<&str> = self.adapters.keys().map(HarnessName::as_str).collect();
        f.debug_struct("AdapterRegistry")
            .field("harnesses", &harnesses)
            .finish()
    }
}

impl AdapterRegistry {
    /// Creates an empty [`AdapterRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an [`AdapterRegistry`] pre-populated with all enabled built-in native adapters.
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut reg = Self::new();
        reg.register(Arc::new(crate::codex::CodexAdapter));
        reg.register(Arc::new(crate::claude_code::ClaudeCodeAdapter));
        reg.register(Arc::new(crate::pi::PiAdapter));
        reg.register(Arc::new(crate::agy::AgyAdapter));
        reg.register(Arc::new(crate::t3code::T3CodeAdapter));
        reg.register(Arc::new(crate::strix::StrixAdapter));
        reg.register(Arc::new(crate::kilo::KiloAdapter));
        reg
    }

    /// Registers or replaces the adapter for `adapter.harness()`.
    pub fn register(&mut self, adapter: Arc<dyn CustomAdapter>) {
        self.adapters.insert(adapter.harness(), adapter);
    }

    /// Alias registering a user-defined [`CustomAdapter`] plugin.
    pub fn register_custom(&mut self, adapter: Arc<dyn CustomAdapter>) {
        self.register(adapter);
    }

    /// Resolves a registered adapter for `harness`.
    #[must_use]
    pub fn get(&self, harness: &HarnessName) -> Option<Arc<dyn CustomAdapter>> {
        self.adapters.get(harness).cloned()
    }

    /// Lists all registered harness identifiers.
    #[must_use]
    pub fn harnesses(&self) -> Vec<HarnessName> {
        self.adapters.keys().cloned().collect()
    }

    /// Discovers sessions across all registered adapters using optional per-harness `roots`.
    pub fn discover_all(
        &self,
        roots_by_harness: &BTreeMap<HarnessName, Vec<PathBuf>>,
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let mut all = Vec::new();
        for (harness, adapter) in &self.adapters {
            let roots = roots_by_harness
                .get(harness)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            all.extend(adapter.discover(roots, ctx)?);
        }
        Ok(all)
    }

    /// Reads a session using the registered adapter for `harness`.
    pub fn read(
        &self,
        harness: &HarnessName,
        target: &Path,
        ctx: &AdapterContext,
    ) -> Result<CodecDecodeOutput, Error> {
        let adapter = self.get(harness).ok_or_else(|| {
            Error::validation(
                "ADAPTER_NOT_REGISTERED",
                format!("no adapter registered for harness '{harness}'"),
            )
        })?;
        adapter.read(target, ctx)
    }

    /// Writes a session using the registered adapter for `harness`.
    pub fn write(
        &self,
        harness: &HarnessName,
        session: &AgentSession,
        target: &Path,
        opts: &AdapterWriteOptions,
        ctx: &AdapterContext,
    ) -> Result<AdapterWriteOutcome, Error> {
        let adapter = self.get(harness).ok_or_else(|| {
            Error::validation(
                "ADAPTER_NOT_REGISTERED",
                format!("no adapter registered for harness '{harness}'"),
            )
        })?;
        adapter.write(session, target, opts, ctx)
    }
}

/// Commits an ordered batch of target files atomically under:
/// 1. Dirty-journal crash-recovery gate (`check_dirty_journals`)
/// 2. Deterministic sorted exclusive advisory file locks (`acquire_lock`)
/// 3. Pre-mutation checksummed backup snapshot (`create_backup`)
/// 4. Atomic per-file writes with automatic rollback on any partial failure (`write_atomic`)
/// 5. Post-write digest finalization (`mark_committed`) and bounded retention pruning (`prune_backups`)
pub fn commit_atomic_files(
    session_id: &str,
    harness: &HarnessName,
    watermark_seq: Option<u64>,
    files: &[(PathBuf, Vec<u8>)],
    opts: &AdapterWriteOptions,
    report: FidelityReport,
    ctx: &AdapterContext,
) -> Result<AdapterWriteOutcome, Error> {
    let target_paths: Vec<PathBuf> = files.iter().map(|(p, _)| p.clone()).collect();
    let unique_sorted_paths: BTreeSet<PathBuf> = target_paths.iter().cloned().collect();
    let mut guards: Vec<Box<dyn LockGuard>> = Vec::new();
    let mut backup_id = None;

    if !opts.externally_coordinated {
        ctx.lock_backup.check_dirty_journals(&target_paths)?;
        for path in &unique_sorted_paths {
            guards.push(
                ctx.lock_backup
                    .acquire_lock(session_id, path, opts.lock_wait)?,
            );
        }
    }

    if opts.dry_run {
        drop(guards);
        return Ok(AdapterWriteOutcome {
            target_paths,
            backup_id: None,
            fidelity_report: report,
            dry_run: true,
        });
    }

    if !opts.externally_coordinated && opts.create_backup && !unique_sorted_paths.is_empty() {
        let specs: Vec<BackupTargetSpec> = unique_sorted_paths
            .iter()
            .map(|p| BackupTargetSpec {
                harness: harness.as_str().to_owned(),
                original_path: p.clone(),
            })
            .collect();
        let rec = ctx.lock_backup.create_backup(BackupRequest::new(
            session_id,
            watermark_seq,
            specs,
            false,
        ))?;
        backup_id = Some(rec.backup_id);
    }

    for (path, bytes) in files {
        if let Err(err) = ctx.storage.write_atomic(path, bytes) {
            if let Some(bid) = &backup_id {
                let _ = ctx.lock_backup.mark_failed(bid);
                let _ = ctx.lock_backup.rollback_backup(bid, true);
            }
            return Err(err);
        }
    }

    if let Some(bid) = &backup_id {
        let mut post_hashes = BTreeMap::new();
        for (path, bytes) in files {
            post_hashes.insert(path.clone(), sha256_bytes_hex(bytes));
        }
        ctx.lock_backup.mark_committed(bid, &post_hashes)?;
        if opts.prune_backups {
            let _ = ctx
                .lock_backup
                .prune_backups(&ctx.retention_policy, ctx.clock.now_unix_secs())?;
        }
    }

    drop(guards);
    Ok(AdapterWriteOutcome {
        target_paths,
        backup_id,
        fidelity_report: report,
        dry_run: false,
    })
}

/// Executes a WAL-safe `BEGIN IMMEDIATE` SQLite transaction alongside atomic sidecar file writes,
/// enforcing dirty-journal crash recovery, exclusive advisory locks, pre-mutation backups, and
/// deterministic rollback on either DB or sidecar write failure.
#[allow(clippy::too_many_arguments)]
pub fn commit_sqlite_and_sidecars<F>(
    session_id: &str,
    harness: &HarnessName,
    watermark_seq: Option<u64>,
    db_path: &Path,
    sidecars: &[(PathBuf, Vec<u8>)],
    opts: &AdapterWriteOptions,
    report: FidelityReport,
    ctx: &AdapterContext,
    tx_fn: F,
) -> Result<AdapterWriteOutcome, Error>
where
    F: FnOnce(&rusqlite::Transaction<'_>) -> Result<(), Error>,
{
    let mut target_paths = Vec::with_capacity(1 + sidecars.len());
    target_paths.push(db_path.to_path_buf());
    for (p, _) in sidecars {
        target_paths.push(p.clone());
    }
    let unique_sorted_paths: BTreeSet<PathBuf> = target_paths.iter().cloned().collect();
    let mut guards: Vec<Box<dyn LockGuard>> = Vec::new();
    let mut backup_id = None;

    if !opts.externally_coordinated {
        ctx.lock_backup.check_dirty_journals(&target_paths)?;
        for path in &unique_sorted_paths {
            guards.push(
                ctx.lock_backup
                    .acquire_lock(session_id, path, opts.lock_wait)?,
            );
        }
    }

    if opts.dry_run {
        drop(guards);
        return Ok(AdapterWriteOutcome {
            target_paths,
            backup_id: None,
            fidelity_report: report,
            dry_run: true,
        });
    }

    if !opts.externally_coordinated && opts.create_backup {
        let specs: Vec<BackupTargetSpec> = unique_sorted_paths
            .iter()
            .map(|p| BackupTargetSpec {
                harness: harness.as_str().to_owned(),
                original_path: p.clone(),
            })
            .collect();
        let rec = ctx.lock_backup.create_backup(BackupRequest::new(
            session_id,
            watermark_seq,
            specs,
            false,
        ))?;
        backup_id = Some(rec.backup_id);
    }

    if let Some(parent) = db_path.parent() {
        ctx.storage.create_dir_all(parent)?;
    }

    let busy_wait = opts.lock_wait.max(Duration::from_millis(250));
    if let Err(err) = with_write_transaction(db_path, busy_wait, tx_fn) {
        if let Some(bid) = &backup_id {
            let _ = ctx.lock_backup.mark_failed(bid);
            let _ = ctx.lock_backup.rollback_backup(bid, true);
        }
        return Err(err);
    }

    for (path, bytes) in sidecars {
        if let Err(err) = ctx.storage.write_atomic(path, bytes) {
            if let Some(bid) = &backup_id {
                let _ = ctx.lock_backup.mark_failed(bid);
                let _ = ctx.lock_backup.rollback_backup(bid, true);
            }
            return Err(err);
        }
    }

    if let Some(bid) = &backup_id {
        let mut post_hashes = BTreeMap::new();
        let db_bytes = fs::read(db_path).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "SQLITE_POSTHASH_READ_FAILED",
                format!("failed hashing committed DB '{}': {err}", db_path.display()),
            )
        })?;
        post_hashes.insert(db_path.to_path_buf(), sha256_bytes_hex(&db_bytes));
        for (path, bytes) in sidecars {
            post_hashes.insert(path.clone(), sha256_bytes_hex(bytes));
        }
        ctx.lock_backup.mark_committed(bid, &post_hashes)?;
        if opts.prune_backups {
            let _ = ctx
                .lock_backup
                .prune_backups(&ctx.retention_policy, ctx.clock.now_unix_secs())?;
        }
    }

    drop(guards);
    Ok(AdapterWriteOutcome {
        target_paths,
        backup_id,
        fidelity_report: report,
        dry_run: false,
    })
}

/// Loop-guarded recursive file collector operating through [`StoragePort`], skipping archived
/// `.superseded-*` and `.orphaned-*` artifacts and guarding against OS symlink cycles.
pub(crate) fn collect_live_files_recursive(
    roots: &[PathBuf],
    storage: &dyn StoragePort,
) -> Result<Vec<PathBuf>, Error> {
    let mut visited_dirs: BTreeSet<PathBuf> = BTreeSet::new();
    let mut visited_files: BTreeSet<PathBuf> = BTreeSet::new();
    let mut queue: Vec<PathBuf> = roots.to_vec();

    while let Some(dir) = queue.pop() {
        if !storage.exists(&dir) {
            continue;
        }
        let visit_key = fs::canonicalize(&dir).unwrap_or_else(|_| dir.clone());
        if !visited_dirs.insert(visit_key) {
            continue;
        }

        let Ok(children) = storage.read_dir_entries(&dir) else {
            // `dir` may itself be a single file passed directly as a root.
            if let Some(name) = dir.file_name().and_then(|s| s.to_str())
                && !is_archived_session_filename(name)
            {
                visited_files.insert(dir);
            }
            continue;
        };

        for child in children {
            let Some(name) = child.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if is_archived_session_filename(name) {
                continue;
            }
            if child.is_dir() {
                queue.push(child);
            } else if !storage.exists(&child) {
                continue;
            } else {
                let is_virtual_dir = storage
                    .read_dir_entries(&child)
                    .map(|entries| !entries.is_empty())
                    .unwrap_or(false);
                if is_virtual_dir {
                    queue.push(child);
                } else {
                    visited_files.insert(child);
                }
            }
        }
    }

    Ok(visited_files.into_iter().collect())
}
