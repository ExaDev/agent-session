//! Transactional single-mode bidirectional delta synchronization orchestrator.

use crate::events::{CancellationToken, SyncEvent};
use crate::ledger::PersistentLedgerStore;
use agent_session_adapters::{
    AdapterContext, AdapterRegistry, AdapterWriteOptions, read_strix_fingerprint,
};
use agent_session_codecs::CodecDecodeOutput;
use agent_session_core::{
    ConflictPolicy, LowerOptions, PeerSnapshot, ProjectionLedger, ProjectionRecord, SyncAction,
    SyncPlan, TunnelPolicy, entry_content_fingerprint, plan_delta_sync,
};
use agent_session_schema::{
    AgentSession, BuiltinHarness, Error, ErrorKind, HarnessName, NativeRowId, SessionEntry,
    SyncCursor, check_json_limits,
};
use agent_session_store::{BackupRequest, BackupTargetSpec, LockGuard, sha256_bytes_hex};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// Native harness peer location bound into a multi-harness session sync group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerTarget {
    /// Target harness identifier (built-in or registered `CustomAdapter`).
    pub harness: HarnessName,
    /// Native session file, rollout path, or SQLite database path.
    pub path: PathBuf,
}

impl PeerTarget {
    /// Constructs a [`PeerTarget`] binding `harness` to native storage `path`.
    #[must_use]
    pub fn new(harness: HarnessName, path: impl Into<PathBuf>) -> Self {
        Self {
            harness,
            path: path.into(),
        }
    }
}

/// Configuration controlling single-mode delta synchronization runs.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SyncOptions {
    /// Evaluate sync delta planning and return projected paths without modifying storage.
    pub dry_run: bool,
    /// Behavior when peers advance concurrently from a shared ancestor.
    pub conflict_policy: ConflictPolicy,
    /// Default tunneling policy when encoding entries to target harnesses.
    pub tunnel_policy: TunnelPolicy,
    /// Fail with `StrictLosslessRefusal` if projecting to any target incurs degradations.
    pub strict_lossless: bool,
    /// Maximum wait duration when acquiring per-target advisory locks.
    pub lock_wait: Duration,
    /// Optional wall-clock execution deadline covering the full sync pass.
    pub deadline: Option<Duration>,
    /// Capture batch pre-mutation backups prior to committing peer writes.
    pub create_backup: bool,
    /// Prune finalized backups matching `retention_policy` after successful commit.
    pub prune_backups: bool,
    /// When `true`, emit [`SyncEvent::Deferred`] instead of returning an error on lock contention.
    pub defer_on_lock_contention: bool,
}

impl Default for SyncOptions {
    fn default() -> Self {
        Self {
            dry_run: false,
            conflict_policy: ConflictPolicy::ForkBranch,
            tunnel_policy: TunnelPolicy::Auto,
            strict_lossless: false,
            lock_wait: Duration::from_millis(250),
            deadline: None,
            create_backup: true,
            prune_backups: true,
            defer_on_lock_contention: false,
        }
    }
}

/// Low-latency trigger descriptor passed from lifecycle hook dispatchers (`Mearman/hookloom`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct HookSyncTrigger {
    /// Originating hook event name (for example `Stop`, `PostCompact`, `SessionEnd`).
    pub hook_event: String,
    /// Harness firing the hook event.
    pub source_harness: HarnessName,
    /// Optional native path modified by the hook emitter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<PathBuf>,
    /// Hard latency cap ensuring hook exit within 1.5s Claude / 3s Codex budgets.
    pub deadline: Duration,
}

impl HookSyncTrigger {
    /// Creates a bounded hook sync trigger with default `1200ms` latency deadline.
    #[must_use]
    pub fn new(hook_event: impl Into<String>, source_harness: HarnessName) -> Self {
        Self {
            hook_event: hook_event.into(),
            source_harness,
            source_path: None,
            deadline: Duration::from_millis(1200),
        }
    }
}

/// Structured outcome produced by [`SyncOrchestrator::sync_once`] and [`SyncOrchestrator::sync_hook_event`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncReport {
    /// Canonical `session.id`.
    pub session_id: String,
    /// Updated canonical IR session snapshot after ingestion and cursor advances.
    pub canonical_session: AgentSession,
    /// Ordered lifecycle events emitted during execution.
    pub events: Vec<SyncEvent>,
    /// True when zero peer targets required mutation and no entries were ingested.
    pub plan_noop: bool,
    /// Number of newly ingested canonical entries from peer stores.
    pub ingested_entries: usize,
    /// Count of echoed native entries suppressed via ledger/origin verification.
    pub echoed_suppressed: usize,
    /// Peer harnesses written during this pass.
    pub projected_targets: Vec<HarnessName>,
    /// Pre-mutation batch backup bundle ID when target mutations were snapshotted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backup_id: Option<String>,
    /// True when execution cleanly deferred due to lock contention or time cap.
    pub deferred: bool,
    /// True if executed under `dry_run`.
    pub dry_run: bool,
}

struct ReadPeerState {
    target: PeerTarget,
    decoded: Option<CodecDecodeOutput>,
    before_native_ids: BTreeSet<String>,
    strix_fp: Option<(u64, Option<NativeRowId>, Option<String>)>,
}

/// Executes transactional bidirectional delta synchronization across heterogeneous harness peers.
#[derive(Clone)]
pub struct SyncOrchestrator {
    adapters: Arc<AdapterRegistry>,
    ctx: AdapterContext,
    ledger_store: PersistentLedgerStore,
}

impl SyncOrchestrator {
    /// Constructs a [`SyncOrchestrator`] persisting ledgers under `state_root` via `ctx.storage`.
    #[must_use]
    pub fn new(
        adapters: Arc<AdapterRegistry>,
        ctx: AdapterContext,
        state_root: impl Into<PathBuf>,
    ) -> Self {
        let storage = Arc::clone(&ctx.storage);
        let limits = ctx.limits.clone();
        Self {
            adapters,
            ctx,
            ledger_store: PersistentLedgerStore::new(state_root, storage, limits),
        }
    }

    /// Returns reference to the underlying [`PersistentLedgerStore`].
    #[must_use]
    pub const fn ledger_store(&self) -> &PersistentLedgerStore {
        &self.ledger_store
    }

    /// Returns reference to configured [`AdapterContext`].
    #[must_use]
    pub const fn context(&self) -> &AdapterContext {
        &self.ctx
    }

    /// Executes one atomic, echo-free bidirectional delta-sync pass across all bound `peers`.
    pub fn sync_once(
        &self,
        canonical_path: Option<&Path>,
        initial_session: Option<&AgentSession>,
        peers: &[PeerTarget],
        opts: &SyncOptions,
        cancel: &CancellationToken,
    ) -> Result<SyncReport, Error> {
        let scoped_cancel = match opts.deadline {
            Some(budget) => cancel.scoped_with_budget(budget),
            None => cancel.clone(),
        };
        if let Err(err) = scoped_cancel.check_cancelled() {
            if opts.defer_on_lock_contention {
                return Ok(Self::deferred_report(
                    canonical_path,
                    initial_session,
                    peers,
                    &self.ctx,
                    err.message,
                ));
            }
            return Err(err);
        }

        if peers.is_empty() && canonical_path.is_none() && initial_session.is_none() {
            return Err(Error::validation(
                "SYNC_NO_SOURCES",
                "sync_once requires at least one peer target, canonical_path, or initial_session",
            ));
        }

        // Gather and sort all filesystem paths participating in this pass for deadlock-free locking.
        let mut all_paths: BTreeSet<PathBuf> = peers.iter().map(|p| p.path.clone()).collect();
        if let Some(cp) = canonical_path {
            all_paths.insert(cp.to_path_buf());
        }
        let path_vec: Vec<PathBuf> = all_paths.iter().cloned().collect();

        // 1. Dirty-journal crash-recovery gate.
        self.ctx.lock_backup.check_dirty_journals(&path_vec)?;

        // Read canonical session header seed (best effort prior to acquiring lock key).
        let canonical_loaded = if let Some(cp) = canonical_path
            && self.ctx.storage.exists(cp)
        {
            Some(self.read_canonical_file(cp)?)
        } else {
            None
        };
        let provisional_session_id: String = canonical_loaded
            .as_ref()
            .map(|s| s.session.id.clone())
            .or_else(|| initial_session.map(|s| s.session.id.clone()))
            .unwrap_or_else(|| "agent-session-sync".to_owned());

        // 2. Acquire sorted exclusive advisory locks on all peer + canonical paths.
        let mut lock_guards: Vec<Box<dyn LockGuard>> = Vec::with_capacity(all_paths.len());
        for path in &all_paths {
            match self
                .ctx
                .lock_backup
                .acquire_lock(&provisional_session_id, path, opts.lock_wait)
            {
                Ok(guard) => lock_guards.push(guard),
                Err(err) if err.kind == ErrorKind::LockContentionDeferred => {
                    drop(lock_guards);
                    if opts.defer_on_lock_contention {
                        let contended_harness = peers.iter().find(|p| p.path == *path).map_or_else(
                            || HarnessName::Builtin(BuiltinHarness::Codex),
                            |p| p.harness.clone(),
                        );
                        let fallback_session = canonical_loaded
                            .clone()
                            .or_else(|| initial_session.cloned())
                            .unwrap_or_else(|| Self::placeholder_session(&provisional_session_id));
                        return Ok(SyncReport {
                            session_id: fallback_session.session.id.clone(),
                            canonical_session: fallback_session,
                            events: vec![SyncEvent::Deferred {
                                harness: contended_harness,
                                path: path.clone(),
                                reason: err.message,
                            }],
                            plan_noop: true,
                            ingested_entries: 0,
                            echoed_suppressed: 0,
                            projected_targets: Vec::new(),
                            backup_id: None,
                            deferred: true,
                            dry_run: opts.dry_run,
                        });
                    }
                    return Err(err);
                }
                Err(err) => return Err(err),
            }
        }

        if let Err(err) = scoped_cancel.check_cancelled() {
            drop(lock_guards);
            if opts.defer_on_lock_contention {
                let fallback_session = canonical_loaded
                    .or_else(|| initial_session.cloned())
                    .unwrap_or_else(|| Self::placeholder_session(&provisional_session_id));
                return Ok(SyncReport {
                    session_id: fallback_session.session.id.clone(),
                    canonical_session: fallback_session,
                    events: vec![SyncEvent::Deferred {
                        harness: peers.first().map_or_else(
                            || HarnessName::Builtin(BuiltinHarness::Codex),
                            |p| p.harness.clone(),
                        ),
                        path: peers
                            .first()
                            .map_or_else(|| PathBuf::from("."), |p| p.path.clone()),
                        reason: err.message,
                    }],
                    plan_noop: true,
                    ingested_entries: 0,
                    echoed_suppressed: 0,
                    projected_targets: Vec::new(),
                    backup_id: None,
                    deferred: true,
                    dry_run: opts.dry_run,
                });
            }
            return Err(err);
        }

        // 3. Read all peers and collect discovery/tail events.
        let mut events: Vec<SyncEvent> = Vec::new();
        let mut read_states: Vec<ReadPeerState> = Vec::with_capacity(peers.len());

        for peer in peers {
            scoped_cancel.check_cancelled()?;
            if self.ctx.storage.exists(&peer.path) {
                let decoded = self.adapters.read(&peer.harness, &peer.path, &self.ctx)?;
                let entry_count = decoded.session.entries.len();
                events.push(SyncEvent::Discovered {
                    harness: peer.harness.clone(),
                    path: peer.path.clone(),
                    entry_count,
                });
                if let Some(tail) = &decoded.incomplete_tail {
                    events.push(SyncEvent::IncompleteTail {
                        harness: peer.harness.clone(),
                        path: peer.path.clone(),
                        offset: tail.offset,
                        buffered_bytes: tail.buffered_bytes,
                    });
                }
                let before_native_ids: BTreeSet<String> = decoded
                    .session
                    .entries
                    .iter()
                    .filter_map(|e| e.base().origin.native_id.clone())
                    .collect();

                let strix_fp = if peer.harness == HarnessName::Builtin(BuiltinHarness::Strix) {
                    if peer.path.exists() {
                        Some(read_strix_fingerprint(&peer.path)?)
                    } else {
                        decoded
                            .session
                            .session
                            .sync_cursors
                            .as_ref()
                            .and_then(|c| c.get(&peer.harness))
                            .and_then(|sc| {
                                sc.native_row_count.map(|cnt| {
                                    (
                                        cnt,
                                        sc.native_first_row_id.clone(),
                                        sc.native_first_row_hash.clone(),
                                    )
                                })
                            })
                    }
                } else {
                    None
                };

                read_states.push(ReadPeerState {
                    target: peer.clone(),
                    decoded: Some(decoded),
                    before_native_ids,
                    strix_fp,
                });
            } else {
                read_states.push(ReadPeerState {
                    target: peer.clone(),
                    decoded: None,
                    before_native_ids: BTreeSet::new(),
                    strix_fp: None,
                });
            }
        }

        // 4. Determine canonical base session + persistent ledger.
        let mut canonical = match (canonical_loaded, initial_session) {
            (Some(c), _) => c,
            (None, Some(init)) => init.clone(),
            (None, None) => Self::bootstrap_empty_canonical(&read_states, peers)?,
        };
        let session_id = canonical.session.id.clone();

        // Ensure canonical has cursor keys for every bound peer so plan_delta_sync projects cleanly.
        {
            let cursors = canonical
                .session
                .sync_cursors
                .get_or_insert_with(BTreeMap::new);
            for peer in peers {
                cursors.entry(peer.harness.clone()).or_default();
            }
        }

        let mut ledger = self.ledger_store.load(&session_id)?;

        // 5. Build PeerSnapshots filtering entries already recorded cleanly in canonical IR.
        let mut snapshots = Vec::with_capacity(read_states.len());
        let observed_at = self.ctx.clock.now_rfc3339();
        for state in &read_states {
            let mut inbound_entries = Vec::new();
            let mut observed_cursor = canonical
                .session
                .sync_cursors
                .as_ref()
                .and_then(|c| c.get(&state.target.harness))
                .cloned()
                .unwrap_or_default();

            if let Some(decoded) = &state.decoded {
                if let Some(peer_cur) = decoded
                    .session
                    .session
                    .sync_cursors
                    .as_ref()
                    .and_then(|c| c.get(&state.target.harness))
                {
                    if peer_cur.native_seq.is_some() {
                        observed_cursor.native_seq = peer_cur.native_seq;
                    }
                    if peer_cur.native_byte_offset.is_some() {
                        observed_cursor.native_byte_offset = peer_cur.native_byte_offset;
                    }
                    if peer_cur.native_session_id.is_some() {
                        observed_cursor.native_session_id = peer_cur.native_session_id.clone();
                    }
                    if peer_cur.native_path.is_some() {
                        observed_cursor.native_path = peer_cur.native_path.clone();
                    }
                }
                for entry in &decoded.session.entries {
                    if !Self::canonical_already_knows(&canonical, entry) {
                        inbound_entries.push(entry.clone());
                    }
                }
            }

            let (observed_row_count, observed_first_row_id, observed_first_row_hash) =
                match &state.strix_fp {
                    Some((cnt, fid, fhash)) => (Some(*cnt), fid.clone(), fhash.clone()),
                    None => (None, None, None),
                };

            snapshots.push(PeerSnapshot {
                harness: state.target.harness.clone(),
                observed_cursor,
                observed_row_count,
                observed_first_row_id,
                observed_first_row_hash,
                inbound_entries,
                base_canonical_entry_id: canonical
                    .session
                    .sync_cursors
                    .as_ref()
                    .and_then(|m| m.get(&state.target.harness))
                    .and_then(|c| c.last_canonical_entry_id.clone()),
                observed_at: observed_at.clone(),
            });
        }

        // 6. Plan delta sync purely in memory.
        let plan = plan_delta_sync(&canonical, &snapshots, &ledger, opts.conflict_policy)?;

        let pre_native_ids: BTreeMap<(HarnessName, PathBuf), BTreeSet<String>> = read_states
            .iter()
            .map(|s| {
                (
                    (s.target.harness.clone(), s.target.path.clone()),
                    s.before_native_ids.clone(),
                )
            })
            .collect();
        let mut report = self.apply_sync_plan_internal(
            &canonical,
            &plan,
            &mut ledger,
            canonical_path,
            peers,
            &pre_native_ids,
            opts,
            &scoped_cancel,
            events,
        )?;
        report.echoed_suppressed = plan.echoed_suppressed;
        drop(lock_guards);
        Ok(report)
    }

    /// Applies an already-computed [`SyncPlan`] atomically across canonical state, ledger, and peers.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_sync_plan(
        &self,
        canonical: &AgentSession,
        plan: &SyncPlan,
        ledger: &mut ProjectionLedger,
        canonical_path: Option<&Path>,
        peers: &[PeerTarget],
        opts: &SyncOptions,
        cancel: &CancellationToken,
    ) -> Result<SyncReport, Error> {
        let empty = BTreeMap::new();
        self.apply_sync_plan_internal(
            canonical,
            plan,
            ledger,
            canonical_path,
            peers,
            &empty,
            opts,
            cancel,
            Vec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_sync_plan_internal(
        &self,
        canonical: &AgentSession,
        plan: &SyncPlan,
        ledger: &mut ProjectionLedger,
        canonical_path: Option<&Path>,
        peers: &[PeerTarget],
        pre_native_ids: &BTreeMap<(HarnessName, PathBuf), BTreeSet<String>>,
        opts: &SyncOptions,
        cancel: &CancellationToken,
        mut events: Vec<SyncEvent>,
    ) -> Result<SyncReport, Error> {
        cancel.check_cancelled()?;
        let session_id = canonical.session.id.clone();
        let mut next_session = canonical.clone();
        let mut ingested_entries: usize = 0;
        let mut projected_map: BTreeMap<HarnessName, Vec<(SessionEntry, String)>> = BTreeMap::new();
        let mut has_compaction_or_fork = false;

        for action in &plan.actions {
            match action {
                SyncAction::AppendCompactionEpoch {
                    harness,
                    previous_epoch,
                    new_epoch,
                    entry,
                } => {
                    has_compaction_or_fork = true;
                    let entry_id = entry.base().id.clone();
                    Self::append_entry_normalized(&mut next_session, entry.clone());
                    let map = next_session
                        .session
                        .sync_cursors
                        .get_or_insert_with(BTreeMap::new);
                    let cur = map.entry(harness.clone()).or_default();
                    cur.compaction_epoch = Some(*new_epoch);
                    events.push(SyncEvent::CompactionEpochAdvanced {
                        harness: harness.clone(),
                        previous_epoch: *previous_epoch,
                        new_epoch: *new_epoch,
                        entry_id,
                    });
                }
                SyncAction::IngestCanonicalEntry { entry } => {
                    ingested_entries += 1;
                    Self::append_entry_normalized(&mut next_session, entry.clone());
                }
                SyncAction::ForkDivergentBranch {
                    harness,
                    new_stream,
                    attached_entries,
                } => {
                    has_compaction_or_fork = true;
                    if !next_session.streams.iter().any(|s| s.id == new_stream.id) {
                        next_session.streams.push(new_stream.clone());
                    }
                    let count = attached_entries.len();
                    for ent in attached_entries {
                        Self::append_entry_normalized(&mut next_session, ent.clone());
                    }
                    events.push(SyncEvent::ConflictBranched {
                        harness: harness.clone(),
                        stream_id: new_stream.id.clone(),
                        entry_count: count,
                    });
                }
                SyncAction::ProjectEntryToTarget {
                    target_harness,
                    canonical_entry,
                    canonical_content_hash,
                } => {
                    projected_map
                        .entry(target_harness.clone())
                        .or_default()
                        .push((canonical_entry.clone(), canonical_content_hash.clone()));
                }
                SyncAction::AdvanceCursor { harness, cursor } => {
                    let map = next_session
                        .session
                        .sync_cursors
                        .get_or_insert_with(BTreeMap::new);
                    let entry = map.entry(harness.clone()).or_default();
                    if cursor.last_canonical_entry_id.is_some() {
                        entry.last_canonical_entry_id = cursor.last_canonical_entry_id.clone();
                    }
                    if cursor.native_byte_offset.is_some() {
                        entry.native_byte_offset = cursor.native_byte_offset;
                    }
                    if cursor.native_seq.is_some() {
                        entry.native_seq = cursor.native_seq;
                    }
                    if cursor.native_row_count.is_some() {
                        entry.native_row_count = cursor.native_row_count;
                    }
                    if cursor.native_first_row_id.is_some() {
                        entry.native_first_row_id = cursor.native_first_row_id.clone();
                    }
                    if cursor.native_first_row_hash.is_some() {
                        entry.native_first_row_hash = cursor.native_first_row_hash.clone();
                    }
                    if cursor.compaction_epoch.is_some() {
                        entry.compaction_epoch = cursor.compaction_epoch;
                    }
                    if cursor.last_synced_at.is_some() {
                        entry.last_synced_at = cursor.last_synced_at.clone();
                    }
                }
                _ => {}
            }
        }

        // Order entries cleanly by seq within each stream and set active_leaf_id.
        next_session.session.updated_at = Some(self.ctx.clock.now_rfc3339());
        let projected_targets: Vec<HarnessName> = projected_map.keys().cloned().collect();
        let has_peer_writes = !projected_targets.is_empty();
        let effective_noop =
            plan.is_noop || (!has_peer_writes && ingested_entries == 0 && !has_compaction_or_fork);

        if opts.dry_run || effective_noop {
            return Ok(SyncReport {
                session_id,
                canonical_session: next_session,
                events,
                plan_noop: effective_noop,
                ingested_entries,
                echoed_suppressed: plan.echoed_suppressed,
                projected_targets,
                backup_id: None,
                deferred: false,
                dry_run: opts.dry_run,
            });
        }

        // Prepare batch backup across every target peer file (+ canonical_path if persisted).
        let mut backup_specs: Vec<BackupTargetSpec> = Vec::new();
        let mut tracked_paths: Vec<PathBuf> = Vec::new();
        for harness in &projected_targets {
            if let Some(peer) = peers.iter().find(|p| &p.harness == harness) {
                backup_specs.push(BackupTargetSpec {
                    harness: harness.as_str().to_owned(),
                    original_path: peer.path.clone(),
                });
                tracked_paths.push(peer.path.clone());
            }
        }
        if let Some(cp) = canonical_path {
            backup_specs.push(BackupTargetSpec {
                harness: "agent-session".to_owned(),
                original_path: cp.to_path_buf(),
            });
            tracked_paths.push(cp.to_path_buf());
        }

        let watermark_seq = next_session.entries.last().map(|e| e.base().seq);
        let backup_id = if opts.create_backup && !backup_specs.is_empty() {
            let rec = self.ctx.lock_backup.create_backup(BackupRequest::new(
                &session_id,
                watermark_seq,
                backup_specs,
                false,
            ))?;
            Some(rec.backup_id)
        } else {
            None
        };

        // Write each projected target via AdapterRegistry (externally coordinated inside batch lock/backup).
        for harness in &projected_targets {
            let Some(peer) = peers.iter().find(|p| &p.harness == harness) else {
                continue;
            };
            cancel.check_cancelled()?;
            let mut write_opts = AdapterWriteOptions::new(harness.clone());
            let mut lower_opts = LowerOptions::new(harness.clone());
            lower_opts.tunnel_policy = opts.tunnel_policy;
            lower_opts.strict_lossless = opts.strict_lossless;
            lower_opts.created_at = next_session.session.updated_at.clone();
            write_opts.lower_options = lower_opts;
            write_opts.dry_run = false;
            write_opts.create_backup = false;
            write_opts.prune_backups = false;
            write_opts.externally_coordinated = true;

            if let Err(err) =
                self.adapters
                    .write(harness, &next_session, &peer.path, &write_opts, &self.ctx)
            {
                if let Some(bid) = &backup_id {
                    let _ = self.ctx.lock_backup.mark_failed(bid);
                    let _ = self.ctx.lock_backup.rollback_backup(bid, true);
                    events.push(SyncEvent::RolledBack {
                        session_id: session_id.clone(),
                        backup_id: bid.clone(),
                        reason: err.message.clone(),
                    });
                }
                return Err(err);
            }
        }

        // Read back projected peers to record freshly minted native IDs & fingerprints into ProjectionLedger.
        for (harness, projected_entries) in &projected_map {
            let Some(peer) = peers.iter().find(|p| &p.harness == harness) else {
                continue;
            };
            let before_ids = pre_native_ids.get(&(harness.clone(), peer.path.clone()));

            if let Ok(after) = self.adapters.read(harness, &peer.path, &self.ctx) {
                let mut seen_new: Vec<&SessionEntry> = after
                    .session
                    .entries
                    .iter()
                    .filter(|e| match (&e.base().origin.native_id, before_ids) {
                        (Some(nid), Some(prev)) => !prev.contains(nid),
                        _ => true,
                    })
                    .collect();

                for (canonical_entry, canonical_hash) in projected_entries {
                    let matched_decoded = seen_new
                        .iter()
                        .position(|d| {
                            entry_content_fingerprint(d).is_ok_and(|dfp| dfp == *canonical_hash)
                        })
                        .or(if seen_new.is_empty() { None } else { Some(0) });

                    if let Some(pos) = matched_decoded {
                        let decoded_ent = seen_new.remove(pos);
                        let native_id = decoded_ent
                            .base()
                            .origin
                            .native_id
                            .clone()
                            .unwrap_or_else(|| canonical_entry.base().id.clone());
                        let decoded_fp = entry_content_fingerprint(decoded_ent)
                            .unwrap_or_else(|_| canonical_hash.clone());

                        ledger.record_projection(ProjectionRecord {
                            canonical_entry_id: canonical_entry.base().id.clone(),
                            target_harness: harness.clone(),
                            projected_native_id: native_id.clone(),
                            projected_content_hash: decoded_fp.clone(),
                        });
                        if decoded_fp != *canonical_hash {
                            ledger.record_projection(ProjectionRecord {
                                canonical_entry_id: format!("{}#canon", canonical_entry.base().id),
                                target_harness: harness.clone(),
                                projected_native_id: format!("{native_id}#canon"),
                                projected_content_hash: canonical_hash.clone(),
                            });
                        }
                    } else {
                        ledger.record_projection(ProjectionRecord {
                            canonical_entry_id: canonical_entry.base().id.clone(),
                            target_harness: harness.clone(),
                            projected_native_id: canonical_entry.base().id.clone(),
                            projected_content_hash: canonical_hash.clone(),
                        });
                    }
                }
                for (extra_idx, extra) in seen_new.into_iter().enumerate() {
                    if let Ok(extra_fp) = entry_content_fingerprint(extra) {
                        let extra_nid =
                            extra.base().origin.native_id.clone().unwrap_or_else(|| {
                                format!("extra:{}:{extra_idx}", extra.base().id)
                            });
                        ledger.record_projection(ProjectionRecord {
                            canonical_entry_id: format!("{}#extra:{extra_idx}", extra.base().id),
                            target_harness: harness.clone(),
                            projected_native_id: extra_nid,
                            projected_content_hash: extra_fp,
                        });
                    }
                }
            }
        }

        // Persist updated canonical file (if requested) and ProjectionLedger cleanly.
        if let Some(cp) = canonical_path
            && let Err(err) = self.write_canonical_file(cp, &next_session)
        {
            if let Some(bid) = &backup_id {
                let _ = self.ctx.lock_backup.mark_failed(bid);
                let _ = self.ctx.lock_backup.rollback_backup(bid, true);
                events.push(SyncEvent::RolledBack {
                    session_id: session_id.clone(),
                    backup_id: bid.clone(),
                    reason: err.message.clone(),
                });
            }
            return Err(err);
        }
        let _ledger_path = self.ledger_store.save(&session_id, ledger)?;

        if let Some(bid) = &backup_id {
            let mut post_hashes = BTreeMap::new();
            for p in &tracked_paths {
                if let Ok(bytes) = self
                    .ctx
                    .storage
                    .read_bytes_bounded(p, self.ctx.limits.max_decompressed_bytes)
                {
                    post_hashes.insert(p.clone(), sha256_bytes_hex(&bytes));
                }
            }
            self.ctx.lock_backup.mark_committed(bid, &post_hashes)?;
            if opts.prune_backups {
                let _ = self
                    .ctx
                    .lock_backup
                    .prune_backups(&self.ctx.retention_policy, self.ctx.clock.now_unix_secs())?;
            }
        }

        events.push(SyncEvent::Committed {
            session_id: session_id.clone(),
            target_harnesses: projected_targets.clone(),
            ingested_count: ingested_entries,
            backup_id: backup_id.clone(),
        });

        Ok(SyncReport {
            session_id,
            canonical_session: next_session,
            events,
            plan_noop: false,
            ingested_entries,
            echoed_suppressed: plan.echoed_suppressed,
            projected_targets,
            backup_id,
            deferred: false,
            dry_run: false,
        })
    }

    /// Low-latency bounded delta-sync path designed for `Mearman/hookloom` lifecycle hooks.
    pub fn sync_hook_event(
        &self,
        canonical_path: Option<&Path>,
        initial_session: Option<&AgentSession>,
        peers: &[PeerTarget],
        trigger: &HookSyncTrigger,
        cancel: &CancellationToken,
    ) -> Result<SyncReport, Error> {
        let opts = SyncOptions {
            deadline: Some(trigger.deadline),
            lock_wait: trigger.deadline.min(Duration::from_millis(200)),
            defer_on_lock_contention: true,
            ..Default::default()
        };
        self.sync_once(canonical_path, initial_session, peers, &opts, cancel)
    }

    /// Cooperative polling watch loop emitting typed [`SyncEvent`]s until canceled or `max_cycles` finishes.
    #[allow(clippy::too_many_arguments)]
    pub fn watch_sessions(
        &self,
        canonical_path: Option<&Path>,
        peers: &[PeerTarget],
        opts: &SyncOptions,
        poll_interval: Duration,
        max_cycles: Option<usize>,
        cancel: &CancellationToken,
        mut on_event: impl FnMut(SyncEvent),
    ) -> Result<usize, Error> {
        let mut watch_opts = opts.clone();
        watch_opts.defer_on_lock_contention = true;

        let mut cycles = 0usize;
        while !cancel.is_cancelled() {
            if max_cycles.is_some_and(|max| cycles >= max) {
                break;
            }
            let report = self.sync_once(canonical_path, None, peers, &watch_opts, cancel)?;
            for ev in report.events {
                on_event(ev);
            }
            cycles += 1;
            if max_cycles.is_some_and(|max| cycles >= max) || cancel.is_cancelled() {
                break;
            }
            thread::sleep(poll_interval);
        }
        Ok(cycles)
    }

    fn canonical_already_knows(canonical: &AgentSession, candidate: &SessionEntry) -> bool {
        let cbase = candidate.base();
        canonical.entries.iter().any(|existing| {
            let ebase = existing.base();
            if ebase.id == cbase.id {
                return true;
            }
            ebase.origin.harness == cbase.origin.harness
                && cbase.origin.native_id.is_some()
                && ebase.origin.native_id == cbase.origin.native_id
        })
    }

    fn append_entry_normalized(session: &mut AgentSession, mut entry: SessionEntry) {
        let eid = entry.base().id.clone();
        if session.entries.iter().any(|e| e.base().id == eid) {
            return;
        }
        let sid = entry.base().stream_id.clone();
        let next_seq = session
            .entries
            .iter()
            .filter(|e| e.base().stream_id == sid)
            .map(|e| e.base().seq)
            .max()
            .map_or(0, |s| s.saturating_add(1));
        if entry.base().seq < next_seq
            || session
                .entries
                .iter()
                .any(|e| e.base().stream_id == sid && e.base().seq == entry.base().seq)
        {
            entry.base_mut().seq = next_seq;
        }
        if let Some(stream) = session.streams.iter_mut().find(|s| s.id == sid) {
            stream.active_leaf_id = Some(eid);
        }
        session.entries.push(entry);
    }

    fn bootstrap_empty_canonical(
        states: &[ReadPeerState],
        peers: &[PeerTarget],
    ) -> Result<AgentSession, Error> {
        let seed = states
            .iter()
            .find_map(|s| s.decoded.as_ref().map(|d| &d.session))
            .ok_or_else(|| {
                Error::validation(
                    "SYNC_NO_READABLE_PEER",
                    "no existing canonical document or readable peer native session found",
                )
            })?;
        let mut skeleton = seed.clone();
        skeleton.entries.clear();
        skeleton.fidelity_report = None;
        for stream in &mut skeleton.streams {
            stream.active_leaf_id = None;
        }
        if let Some(state) = &mut skeleton.session.active_state {
            state.active_leaf_id = None;
        }
        let mut cursors: BTreeMap<HarnessName, SyncCursor> = BTreeMap::new();
        for peer in peers {
            cursors.insert(peer.harness.clone(), SyncCursor::default());
        }
        skeleton.session.sync_cursors = Some(cursors);
        Ok(skeleton)
    }

    fn placeholder_session(session_id: &str) -> AgentSession {
        use agent_session_schema::{
            ExecutionStream, SessionMetadata, SessionOrigin, StreamKind, WorkspaceInfo,
        };
        AgentSession {
            schema_uri: Some(agent_session_schema::CANONICAL_SESSION_SCHEMA_ID.to_owned()),
            spec_version: agent_session_schema::SPEC_VERSION.to_owned(),
            extensions: None,
            session: SessionMetadata {
                id: session_id.to_owned(),
                title: None,
                slug: None,
                created_at: "1970-01-01T00:00:00Z".to_owned(),
                updated_at: Some("1970-01-01T00:00:00Z".to_owned()),
                archived_at: None,
                workspace: WorkspaceInfo {
                    cwd: ".".to_owned(),
                    roots: None,
                    project_id: None,
                    git: None,
                    sandboxes: None,
                },
                origin: SessionOrigin {
                    harness: HarnessName::Builtin(BuiltinHarness::Codex),
                    harness_version: None,
                    schema_version: None,
                    surface: None,
                    native_session_id: None,
                    native_path: None,
                    parent_session_ref: None,
                    raw_metadata: None,
                },
                active_state: None,
                usage_totals: None,
                provider_bindings: None,
                sync_cursors: None,
            },
            streams: vec![ExecutionStream {
                id: "main".to_owned(),
                kind: StreamKind::Main,
                parent_stream_id: None,
                spawned_by_entry_id: None,
                spawned_by_tool_call_id: None,
                depth: Some(0),
                name: None,
                role: None,
                nickname: None,
                agent_path: None,
                status: None,
                wait_kind: None,
                active_leaf_id: None,
                model: None,
                fork_lineage: None,
                raw_metadata: None,
            }],
            entries: Vec::new(),
            artifacts: None,
            harness_state: None,
            fidelity_report: None,
        }
    }

    fn deferred_report(
        canonical_path: Option<&Path>,
        initial_session: Option<&AgentSession>,
        peers: &[PeerTarget],
        _ctx: &AdapterContext,
        reason: String,
    ) -> SyncReport {
        let sid = initial_session
            .map(|s| s.session.id.as_str())
            .unwrap_or("agent-session-sync");
        let fallback = initial_session
            .cloned()
            .unwrap_or_else(|| Self::placeholder_session(sid));
        let harness = peers.first().map_or_else(
            || HarnessName::Builtin(BuiltinHarness::Codex),
            |p| p.harness.clone(),
        );
        let path = peers
            .first()
            .map(|p| p.path.clone())
            .or_else(|| canonical_path.map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        SyncReport {
            session_id: fallback.session.id.clone(),
            canonical_session: fallback,
            events: vec![SyncEvent::Deferred {
                harness,
                path,
                reason,
            }],
            plan_noop: true,
            ingested_entries: 0,
            echoed_suppressed: 0,
            projected_targets: Vec::new(),
            backup_id: None,
            deferred: true,
            dry_run: false,
        }
    }

    fn read_canonical_file(&self, path: &Path) -> Result<AgentSession, Error> {
        let bytes = self
            .ctx
            .storage
            .read_bytes_bounded(path, self.ctx.limits.max_decompressed_bytes)?;
        let val: Value = serde_json::from_slice(&bytes).map_err(|err| {
            Error::codec(
                "CANONICAL_INVALID_JSON",
                format!("corrupt canonical session '{}': {err}", path.display()),
            )
        })?;
        check_json_limits(&val, &self.ctx.limits)?;
        serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "CANONICAL_SCHEMA_INVALID",
                format!("invalid canonical session '{}': {err}", path.display()),
            )
        })
    }

    fn write_canonical_file(&self, path: &Path, session: &AgentSession) -> Result<(), Error> {
        if let Some(parent) = path.parent() {
            self.ctx.storage.create_dir_all(parent)?;
        }
        let bytes = serde_json::to_vec_pretty(session).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "CANONICAL_SERIALIZE_ERROR",
                format!("failed serializing canonical session: {err}"),
            )
        })?;
        self.ctx.storage.write_atomic(path, &bytes)
    }
}
