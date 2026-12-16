//! Single-mode bidirectional delta sync planning, Projection Ledger echo filter, and compaction epoch detection.

use agent_session_schema::{
    AgentSession, CompactionEntry, CompactionTrigger, EntryBase, EntryOrigin, Error,
    ExecutionStream, ForkLineage, HarnessName, NativeRowId, SessionEntry, StreamKind, SyncCursor,
    sha256_canonical_json,
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Policy governing concurrent divergence between two synchronized peer harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ConflictPolicy {
    /// Materialize deterministic `fork_branch` streams preserving both divergent histories.
    #[default]
    ForkBranch,
    /// Reject concurrent non-linear divergence with `ErrorKind::ConflictError`.
    StrictLinear,
}

/// Entry mapping inside the Bidirectional Projection Ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionRecord {
    /// Canonical entry ID inside the central IR store.
    pub canonical_entry_id: String,
    /// Target harness onto which the entry was projected.
    pub target_harness: HarnessName,
    /// Fresh native ID minted or stored on `target_harness`.
    pub projected_native_id: String,
    /// RFC 8785 canonical SHA-256 content hash for echo suppression when native IDs are synthetic/rotated.
    pub projected_content_hash: String,
}

/// Bidirectional index preventing sync echo loops across `$A \leftrightarrow B \leftrightarrow C$`
/// even when targets mint new native entry IDs upon insertion.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionLedger {
    by_target_native: BTreeMap<(HarnessName, String), ProjectionRecord>,
    by_target_hash: BTreeMap<(HarnessName, String), String>,
    canonical_targets: BTreeMap<(String, HarnessName), ProjectionRecord>,
}

impl ProjectionLedger {
    /// Creates an empty [`ProjectionLedger`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Records a committed outward projection from `canonical_entry_id` onto `target_harness`.
    pub fn record_projection(&mut self, record: ProjectionRecord) {
        self.by_target_native.insert(
            (
                record.target_harness.clone(),
                record.projected_native_id.clone(),
            ),
            record.clone(),
        );
        self.by_target_hash.insert(
            (
                record.target_harness.clone(),
                record.projected_content_hash.clone(),
            ),
            record.canonical_entry_id.clone(),
        );
        self.canonical_targets.insert(
            (
                record.canonical_entry_id.clone(),
                record.target_harness.clone(),
            ),
            record,
        );
    }

    /// Returns `true` if an inbound record observed from `harness` was originally projected
    /// onto `harness` by a previous sync pass (matching either minted native ID or content digest).
    #[must_use]
    pub fn is_echo(
        &self,
        harness: &HarnessName,
        native_id: Option<&str>,
        content_hash: &str,
    ) -> bool {
        if let Some(nid) = native_id
            && self
                .by_target_native
                .contains_key(&(harness.clone(), nid.to_owned()))
        {
            return true;
        }
        self.by_target_hash
            .contains_key(&(harness.clone(), content_hash.to_owned()))
    }

    /// Returns `true` if `canonical_entry_id` has already been projected to `target_harness`.
    #[must_use]
    pub fn has_projected(&self, canonical_entry_id: &str, target_harness: &HarnessName) -> bool {
        self.canonical_targets
            .contains_key(&(canonical_entry_id.to_owned(), target_harness.clone()))
    }

    /// Exports all recorded outward projections as a deterministic flat list for JSON persistence.
    #[must_use]
    pub fn records(&self) -> Vec<ProjectionRecord> {
        self.canonical_targets.values().cloned().collect()
    }

    /// Reconstructs a [`ProjectionLedger`] from persisted [`ProjectionRecord`] entries.
    #[must_use]
    pub fn from_records(records: impl IntoIterator<Item = ProjectionRecord>) -> Self {
        let mut ledger = Self::new();
        for record in records {
            ledger.record_projection(record);
        }
        ledger
    }
}

/// Current state snapshot observed from one native harness prior to delta planning.
#[derive(Debug, Clone, PartialEq)]
pub struct PeerSnapshot {
    /// Bound harness identifier.
    pub harness: HarnessName,
    /// Latest known or updated cursor fields (`native_byte_offset`, `native_seq`, `native_session_id`, etc.).
    pub observed_cursor: SyncCursor,
    /// Current native row count (for Strix destructive compaction epoch detection).
    pub observed_row_count: Option<u64>,
    /// Current native first row ID (paired with hash for rewrite detection).
    pub observed_first_row_id: Option<NativeRowId>,
    /// Current native first row digest.
    pub observed_first_row_hash: Option<String>,
    /// Newly tailed inbound entries observed after the prior `SyncCursor`.
    pub inbound_entries: Vec<SessionEntry>,
    /// Canonical head entry ID from which this peer's `inbound_entries` branched.
    pub base_canonical_entry_id: Option<String>,
    /// Timestamp used if generating a compaction epoch boundary entry.
    pub observed_at: String,
}

/// Action planned by [`plan_delta_sync`] for atomic transactional application by native storage.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum SyncAction {
    /// Destructive in-place compaction detected (`strix`): increment epoch and preserve boundary.
    AppendCompactionEpoch {
        /// Harness exhibiting destructive in-place rewrite.
        harness: HarnessName,
        /// Previous compaction epoch number.
        previous_epoch: u64,
        /// Incremented compaction epoch number.
        new_epoch: u64,
        /// Non-destructive canonical compaction record appended to IR.
        entry: SessionEntry,
    },
    /// Admit a non-echo inbound entry into the canonical IR timeline.
    IngestCanonicalEntry {
        /// Inbound canonical entry.
        entry: SessionEntry,
    },
    /// Attach concurrent divergent entries onto a deterministic `fork_branch` stream.
    ForkDivergentBranch {
        /// Peer harness whose concurrent edits created the fork branch.
        harness: HarnessName,
        /// Newly synthesized `ExecutionStream` (`kind: ForkBranch`).
        new_stream: ExecutionStream,
        /// Inbound entries rebound to `new_stream.id`.
        attached_entries: Vec<SessionEntry>,
    },
    /// Project a canonical entry outward to `target_harness` (`entry.origin.harness != target_harness`).
    ProjectEntryToTarget {
        /// Target peer receiving the delta.
        target_harness: HarnessName,
        /// Canonical entry to project and insert into [`ProjectionLedger`].
        canonical_entry: SessionEntry,
        /// Computed RFC 8785 digest for echo suppression on future cycles.
        canonical_content_hash: String,
    },
    /// Advance peer [`SyncCursor`] watermark after commit.
    AdvanceCursor {
        /// Bound peer harness.
        harness: HarnessName,
        /// Updated cursor state to persist.
        cursor: SyncCursor,
    },
}

/// Complete deterministic synchronization plan ready for pre-mutation backup and atomic commit.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SyncPlan {
    /// Ordered synchronization operations.
    pub actions: Vec<SyncAction>,
    /// Number of inbound echo entries filtered out.
    pub echoed_suppressed: usize,
    /// True if no mutations on any peer target are needed.
    pub is_noop: bool,
}

/// Computes a deterministic canonical SHA-256 fingerprint of an entry's semantic payload
/// (excluding transport-specific `id`/`seq`/`origin`) for ledger echo matching.
pub fn entry_content_fingerprint(entry: &SessionEntry) -> Result<String, Error> {
    let mut val = serde_json::to_value(entry).map_err(|err| {
        Error::codec(
            "SYNC_FINGERPRINT_ERROR",
            format!("failed serializing entry: {err}"),
        )
    })?;
    if let Some(obj) = val.as_object_mut() {
        obj.remove("id");
        obj.remove("seq");
        obj.remove("origin");
        obj.remove("parent_id");
    }
    sha256_canonical_json(&val)
}

fn destructive_rewrite_detected(prior: Option<&SyncCursor>, snap: &PeerSnapshot) -> bool {
    let Some(prev) = prior else {
        return false;
    };
    if let (Some(prev_cnt), Some(curr_cnt)) = (prev.native_row_count, snap.observed_row_count)
        && curr_cnt < prev_cnt
    {
        return true;
    }
    if let (Some(prev_id), Some(curr_id)) = (&prev.native_first_row_id, &snap.observed_first_row_id)
        && prev_id != curr_id
    {
        return true;
    }
    if let (Some(prev_hash), Some(curr_hash)) =
        (&prev.native_first_row_hash, &snap.observed_first_row_hash)
        && prev_hash != curr_hash
    {
        return true;
    }
    false
}

/// Computes a pure in-memory bidirectional delta sync plan across bound peers without touching I/O.
pub fn plan_delta_sync(
    session: &AgentSession,
    peers: &[PeerSnapshot],
    ledger: &ProjectionLedger,
    conflict_policy: ConflictPolicy,
) -> Result<SyncPlan, Error> {
    let existing_cursors = session.session.sync_cursors.as_ref();
    let existing_ids: BTreeSet<&str> = session
        .entries
        .iter()
        .map(|e| e.base().id.as_str())
        .collect();
    let mut next_seq = session
        .entries
        .iter()
        .map(|e| e.base().seq)
        .max()
        .map_or(0, |m| m + 1);
    let main_stream_id = session
        .streams
        .iter()
        .find(|s| s.kind == StreamKind::Main)
        .or_else(|| session.streams.first())
        .map_or_else(|| "main".to_owned(), |s| s.id.clone());

    type AcceptedPeerBatch = (
        String,
        HarnessName,
        Option<String>,
        Vec<(SessionEntry, String)>,
    );
    let mut actions = Vec::new();
    let mut echoed_suppressed = 0usize;
    let mut accepted_per_peer: Vec<AcceptedPeerBatch> = Vec::new();

    for peer in peers {
        let prior_cursor = existing_cursors.and_then(|m| m.get(&peer.harness));
        if destructive_rewrite_detected(prior_cursor, peer) {
            let prev_epoch = prior_cursor.and_then(|c| c.compaction_epoch).unwrap_or(0);
            let new_epoch = prev_epoch + 1;
            let comp_entry = SessionEntry::Compaction(CompactionEntry {
                base: EntryBase {
                    id: format!("compact-epoch-{}-{}", peer.harness.as_str(), new_epoch),
                    stream_id: main_stream_id.clone(),
                    seq: next_seq,
                    parent_id: session.entries.last().map(|e| e.base().id.clone()),
                    logical_parent_id: None,
                    timestamp: peer.observed_at.clone(),
                    completed_at: None,
                    origin: EntryOrigin {
                        harness: peer.harness.clone(),
                        native_id: None,
                        native_type: Some("destructive_compaction_epoch".to_owned()),
                        native_stream_id: None,
                        native_seq: None,
                        raw: None,
                        raw_protobuf_b64: None,
                        extra_fields: None,
                    },
                    annotations: None,
                },
                trigger: CompactionTrigger::DestructiveRewrite,
                summary: format!(
                    "Detected destructive in-place rewrite on '{}' (epoch {} -> {}); preserved historical IR",
                    peer.harness, prev_epoch, new_epoch
                ),
                recent: None,
                first_kept_entry_id: None,
                replacement_entries: None,
                pre_tokens: None,
                post_tokens: None,
                window_id: None,
                window_number: Some(new_epoch),
                system_checkpoint: None,
                usage: None,
                details: None,
                from_extension: None,
            });
            next_seq += 1;
            actions.push(SyncAction::AppendCompactionEpoch {
                harness: peer.harness.clone(),
                previous_epoch: prev_epoch,
                new_epoch,
                entry: comp_entry,
            });
        }

        let mut accepted = Vec::new();
        for entry in &peer.inbound_entries {
            let base = entry.base();
            if existing_ids.contains(base.id.as_str()) {
                echoed_suppressed += 1;
                continue;
            }
            if base.origin.harness == peer.harness {
                // OK, native origin matches observed peer unless recorded as echo in ledger.
            }
            let fp = entry_content_fingerprint(entry)?;
            if ledger.is_echo(&peer.harness, base.origin.native_id.as_deref(), &fp) {
                echoed_suppressed += 1;
                continue;
            }
            accepted.push((entry.clone(), fp));
        }

        if !accepted.is_empty() {
            let first_ts = accepted.first().map_or_else(
                || peer.observed_at.clone(),
                |(e, _)| e.base().timestamp.clone(),
            );
            accepted_per_peer.push((
                first_ts,
                peer.harness.clone(),
                peer.base_canonical_entry_id.clone(),
                accepted,
            ));
        }
    }

    accepted_per_peer.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut canonical_deltas: Vec<(SessionEntry, String)> = Vec::new();
    let mut has_target_writes = false;

    if accepted_per_peer.len() > 1 && conflict_policy == ConflictPolicy::StrictLinear {
        return Err(Error::conflict(
            "CONCURRENT_LINEAR_DIVERGENCE",
            format!(
                "{} peer harnesses advanced concurrently under StrictLinear conflict policy",
                accepted_per_peer.len()
            ),
        ));
    }

    for (idx, (_, harness, base_entry_id, entries)) in accepted_per_peer.into_iter().enumerate() {
        if idx == 0 {
            for (entry, fp) in entries {
                canonical_deltas.push((entry.clone(), fp));
                actions.push(SyncAction::IngestCanonicalEntry { entry });
            }
        } else {
            let fork_stream_id = format!("fork-{}-{idx}", harness.as_str());
            let new_stream = ExecutionStream {
                id: fork_stream_id.clone(),
                kind: StreamKind::ForkBranch,
                parent_stream_id: Some(main_stream_id.clone()),
                spawned_by_entry_id: base_entry_id.clone(),
                spawned_by_tool_call_id: None,
                depth: Some(1),
                name: Some(format!("Concurrent branch from {harness}")),
                role: None,
                nickname: None,
                agent_path: None,
                status: None,
                wait_kind: None,
                active_leaf_id: entries.last().map(|(e, _)| e.base().id.clone()),
                model: None,
                fork_lineage: Some(ForkLineage {
                    forked_from_stream_id: Some(main_stream_id.clone()),
                    forked_from_entry_id: base_entry_id,
                    forked_from_seq_exclusive: None,
                    history_base_ref: None,
                }),
                raw_metadata: None,
            };
            let mut rebound = Vec::with_capacity(entries.len());
            for (mut entry, fp) in entries {
                entry.base_mut().stream_id = fork_stream_id.clone();
                canonical_deltas.push((entry.clone(), fp));
                rebound.push(entry);
            }
            actions.push(SyncAction::ForkDivergentBranch {
                harness,
                new_stream,
                attached_entries: rebound,
            });
        }
    }

    for target_peer in peers {
        for (entry, fp) in &canonical_deltas {
            if entry.base().origin.harness == target_peer.harness {
                continue;
            }
            if ledger.has_projected(&entry.base().id, &target_peer.harness) {
                continue;
            }
            has_target_writes = true;
            actions.push(SyncAction::ProjectEntryToTarget {
                target_harness: target_peer.harness.clone(),
                canonical_entry: entry.clone(),
                canonical_content_hash: fp.clone(),
            });
        }
    }

    for peer in peers {
        let mut next_cursor = peer.observed_cursor.clone();
        let prior = existing_cursors.and_then(|m| m.get(&peer.harness));
        if destructive_rewrite_detected(prior, peer) {
            let prev_epoch = prior.and_then(|c| c.compaction_epoch).unwrap_or(0);
            next_cursor.compaction_epoch = Some(prev_epoch + 1);
        }
        next_cursor.last_synced_at = Some(peer.observed_at.clone());
        actions.push(SyncAction::AdvanceCursor {
            harness: peer.harness.clone(),
            cursor: next_cursor,
        });
    }

    Ok(SyncPlan {
        actions,
        echoed_suppressed,
        is_noop: !has_target_writes && canonical_deltas.is_empty(),
    })
}
