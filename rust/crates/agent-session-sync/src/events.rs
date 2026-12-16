//! Cooperative cancellation tokens and typed observable [`SyncEvent`] records.

use agent_session_schema::{Error, ErrorKind, HarnessName};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Cooperative, thread-safe cancellation and execution budget token containing zero OS signal handlers.
#[derive(Debug, Clone, Default)]
pub struct CancellationToken {
    cancelled: Arc<AtomicBool>,
    deadline: Option<Instant>,
}

impl CancellationToken {
    /// Creates an uncanceled token with no execution deadline.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an uncanceled token expiring after `budget`.
    #[must_use]
    pub fn with_deadline(budget: Duration) -> Self {
        Self {
            cancelled: Arc::new(AtomicBool::new(false)),
            deadline: Some(Instant::now() + budget),
        }
    }

    /// Returns a derived token whose deadline is capped cleanly to `min(self.deadline, now + budget)`
    /// while sharing the parent cancellation flag.
    #[must_use]
    pub fn scoped_with_budget(&self, budget: Duration) -> Self {
        let target = Instant::now() + budget;
        let deadline = match self.deadline {
            Some(existing) => Some(existing.min(target)),
            None => Some(target),
        };
        Self {
            cancelled: Arc::clone(&self.cancelled),
            deadline,
        }
    }

    /// Requests cooperative cancellation for any orchestrator or watch loop sharing this token.
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    /// Returns `true` when canceled explicitly or once the deadline has elapsed.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
            || self.deadline.is_some_and(|dl| Instant::now() >= dl)
    }

    /// Returns remaining wall-clock budget before expiration, if bounded.
    #[must_use]
    pub fn remaining_budget(&self) -> Option<Duration> {
        self.deadline
            .map(|dl| dl.saturating_duration_since(Instant::now()))
    }

    /// Fails cleanly with [`ErrorKind::LockContentionDeferred`] when canceled or timed out.
    pub fn check_cancelled(&self) -> Result<(), Error> {
        if self.cancelled.load(Ordering::SeqCst) {
            return Err(Error::new(
                ErrorKind::LockContentionDeferred,
                "SYNC_CANCELLED",
                "synchronization cancelled via CancellationToken",
            ));
        }
        if self.deadline.is_some_and(|dl| Instant::now() >= dl) {
            return Err(Error::new(
                ErrorKind::LockContentionDeferred,
                "SYNC_DEADLINE_EXCEEDED",
                "synchronization budget expired cleanly before completion",
            ));
        }
        Ok(())
    }
}

/// Observable lifecycle events emitted during one-shot, hook, or watch synchronization passes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
#[non_exhaustive]
pub enum SyncEvent {
    /// A peer harness native store was read successfully during delta discovery.
    Discovered {
        /// Peer harness observed.
        harness: HarnessName,
        /// Primary native path or database file read.
        path: PathBuf,
        /// Number of native session entries decoded in this snapshot.
        entry_count: usize,
    },
    /// Synchronization deferred cleanly due to active writer contention, timeout, or cancellation.
    Deferred {
        /// Peer harness or path causing contention.
        harness: HarnessName,
        /// Contended path when applicable.
        path: PathBuf,
        /// Structured reason describing why the pass deferred without mutating targets.
        reason: String,
    },
    /// Destructive in-place compaction observed (`strix`); epoch incremented preserving history.
    CompactionEpochAdvanced {
        /// Peer harness where compaction rewrite occurred.
        harness: HarnessName,
        /// Prior recorded compaction epoch.
        previous_epoch: u64,
        /// New incremented compaction epoch.
        new_epoch: u64,
        /// Canonical synthesized compaction entry ID.
        entry_id: String,
    },
    /// Concurrent peer advancement materialized into an explicit `fork_branch` stream.
    ConflictBranched {
        /// Peer harness whose concurrent turns were branched.
        harness: HarnessName,
        /// Newly assigned fork branch stream ID.
        stream_id: String,
        /// Count of entries placed onto the forked branch.
        entry_count: usize,
    },
    /// Sync transaction committed atomically across canonical IR, ledger, and projected targets.
    Committed {
        /// Canonical `session.id`.
        session_id: String,
        /// Harnesses modified during this commit.
        target_harnesses: Vec<HarnessName>,
        /// Number of newly ingested canonical entries from peers.
        ingested_count: usize,
        /// Pre-mutation batch backup bundle ID when backups were created.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        backup_id: Option<String>,
    },
    /// Multi-target commit failure triggered deterministic pre-mutation rollback.
    RolledBack {
        /// Canonical `session.id`.
        session_id: String,
        /// Restored pre-mutation batch backup bundle ID.
        backup_id: String,
        /// Diagnostic error reason triggering rollback.
        reason: String,
    },
    /// Live peer writer left an un-terminated trailing line; read watermark stopped cleanly prior to EOF.
    IncompleteTail {
        /// Harness exhibiting a partial trailing log line.
        harness: HarnessName,
        /// Native log file path.
        path: PathBuf,
        /// Last valid newline-delimited byte offset.
        offset: u64,
        /// Number of buffered incomplete trailing bytes skipped.
        buffered_bytes: usize,
    },
}
