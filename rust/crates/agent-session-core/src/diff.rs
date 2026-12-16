//! Structural difference engine comparing two Agent Session documents or live vs IR states.

use agent_session_schema::{AgentSession, HarnessName};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// Change summary for a stream's active leaf between two documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeafDiff {
    /// Stream identifier.
    pub stream_id: String,
    /// Active leaf in left document.
    pub left_leaf_id: Option<String>,
    /// Active leaf in right document.
    pub right_leaf_id: Option<String>,
}

/// Structural delta returned by [`diff_sessions`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct SessionDiff {
    /// Streams present only in the left document.
    pub stream_ids_only_left: Vec<String>,
    /// Streams present only in the right document.
    pub stream_ids_only_right: Vec<String>,
    /// Entry IDs present only in the left document.
    pub entry_ids_only_left: Vec<String>,
    /// Entry IDs present only in the right document.
    pub entry_ids_only_right: Vec<String>,
    /// Number of entry IDs shared identically across both documents.
    pub common_entry_count: usize,
    /// Per-stream active leaf divergences.
    pub active_leaf_changes: Vec<LeafDiff>,
    /// Bound harnesses whose `sync_cursors` differ between left and right.
    pub unsynced_harnesses: Vec<HarnessName>,
    /// True if both documents match across streams, entries, leaves, and cursors.
    pub identical: bool,
}

/// Computes a deterministic structural diff across streams, entries, active leaves, and cursors.
#[must_use]
pub fn diff_sessions(left: &AgentSession, right: &AgentSession) -> SessionDiff {
    let left_streams: BTreeSet<&str> = left.streams.iter().map(|s| s.id.as_str()).collect();
    let right_streams: BTreeSet<&str> = right.streams.iter().map(|s| s.id.as_str()).collect();

    let stream_ids_only_left: Vec<String> = left_streams
        .difference(&right_streams)
        .map(|s| (*s).to_owned())
        .collect();
    let stream_ids_only_right: Vec<String> = right_streams
        .difference(&left_streams)
        .map(|s| (*s).to_owned())
        .collect();

    let left_entries: BTreeSet<&str> = left.entries.iter().map(|e| e.base().id.as_str()).collect();
    let right_entries: BTreeSet<&str> =
        right.entries.iter().map(|e| e.base().id.as_str()).collect();

    let entry_ids_only_left: Vec<String> = left_entries
        .difference(&right_entries)
        .map(|s| (*s).to_owned())
        .collect();
    let entry_ids_only_right: Vec<String> = right_entries
        .difference(&left_entries)
        .map(|s| (*s).to_owned())
        .collect();
    let common_entry_count = left_entries.intersection(&right_entries).count();

    let mut active_leaf_changes = Vec::new();
    for ls in &left.streams {
        if let Some(rs) = right.streams.iter().find(|s| s.id == ls.id)
            && ls.active_leaf_id != rs.active_leaf_id
        {
            active_leaf_changes.push(LeafDiff {
                stream_id: ls.id.clone(),
                left_leaf_id: ls.active_leaf_id.clone(),
                right_leaf_id: rs.active_leaf_id.clone(),
            });
        }
    }

    let mut unsynced_harnesses = BTreeSet::new();
    if let Some(lc) = &left.session.sync_cursors {
        for (h, cur) in lc {
            if right.session.sync_cursors.as_ref().and_then(|rc| rc.get(h)) != Some(cur) {
                unsynced_harnesses.insert(h.clone());
            }
        }
    }
    if let Some(rc) = &right.session.sync_cursors {
        for (h, cur) in rc {
            if left.session.sync_cursors.as_ref().and_then(|lc| lc.get(h)) != Some(cur) {
                unsynced_harnesses.insert(h.clone());
            }
        }
    }

    let unsynced_harnesses: Vec<HarnessName> = unsynced_harnesses.into_iter().collect();
    let identical = stream_ids_only_left.is_empty()
        && stream_ids_only_right.is_empty()
        && entry_ids_only_left.is_empty()
        && entry_ids_only_right.is_empty()
        && active_leaf_changes.is_empty()
        && unsynced_harnesses.is_empty();

    SessionDiff {
        stream_ids_only_left,
        stream_ids_only_right,
        entry_ids_only_left,
        entry_ids_only_right,
        common_entry_count,
        active_leaf_changes,
        unsynced_harnesses,
        identical,
    }
}
