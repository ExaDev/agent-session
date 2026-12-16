//! Canonical IR graph, branch traversal, Claude streaming dedupe, and Codex UI-mirror folding.

use agent_session_schema::{
    AgentSession, ClaudeCodeHarnessState, ContentBlock, ContextEditOperation, Error,
    ExecutionStream, HarnessStateMap, SessionEntry, StreamKind, TextBlock, TextOrBlocks,
};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, BTreeSet};

/// Resolved active branch sequence along with applied context edit metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveBranchView {
    /// Selected execution stream metadata.
    pub stream: ExecutionStream,
    /// Ordered root-to-leaf canonical entries along the active branch.
    pub entries: Vec<SessionEntry>,
    /// Canonical entry IDs omitted by `ContextEditEntry` overlays when requested.
    pub omitted_entry_ids: Vec<String>,
    /// Canonical entry IDs modified non-destructively by `ContextEditEntry` replacements.
    pub replaced_entry_ids: Vec<String>,
}

/// Lists all execution streams in deterministic order (`main` first if present, then by `id`).
#[must_use]
pub fn list_streams(session: &AgentSession) -> Vec<ExecutionStream> {
    session.streams.clone()
}

/// Resolves the root-to-leaf entry branch for `stream_id` (or the session's active stream).
///
/// Supports multi-root trees/DAGs via `parent_id` (and optional `logical_parent_id` across
/// compaction boundaries) with cycle detection, as well as linear parentless streams.
pub fn traverse_active_branch(
    session: &AgentSession,
    stream_id: Option<&str>,
    apply_context_edits: bool,
    follow_logical_parents: bool,
) -> Result<ActiveBranchView, Error> {
    let resolved_stream_id = stream_id
        .map(str::to_owned)
        .or_else(|| {
            session
                .session
                .active_state
                .as_ref()
                .and_then(|s| s.active_stream_id.clone())
        })
        .or_else(|| {
            session
                .streams
                .iter()
                .find(|s| s.kind == StreamKind::Main)
                .map(|s| s.id.clone())
        })
        .or_else(|| session.streams.first().map(|s| s.id.clone()))
        .ok_or_else(|| {
            Error::validation("NO_STREAMS", "session declares zero execution streams")
        })?;

    let stream = session
        .streams
        .iter()
        .find(|s| s.id == resolved_stream_id)
        .cloned()
        .ok_or_else(|| {
            Error::validation(
                "UNKNOWN_STREAM_ID",
                format!("stream '{resolved_stream_id}' does not exist in session"),
            )
        })?;

    let stream_entries: Vec<&SessionEntry> = session
        .entries
        .iter()
        .filter(|e| e.base().stream_id == resolved_stream_id)
        .collect();

    if stream_entries.is_empty() {
        return Ok(ActiveBranchView {
            stream,
            entries: Vec::new(),
            omitted_entry_ids: Vec::new(),
            replaced_entry_ids: Vec::new(),
        });
    }

    let by_id: BTreeMap<&str, &SessionEntry> = session
        .entries
        .iter()
        .map(|e| (e.base().id.as_str(), e))
        .collect();

    let leaf_id = stream
        .active_leaf_id
        .as_deref()
        .filter(|id| by_id.contains_key(id))
        .or_else(|| {
            session
                .session
                .active_state
                .as_ref()
                .and_then(|s| s.active_leaf_id.as_deref())
                .filter(|id| {
                    by_id
                        .get(id)
                        .is_some_and(|e| e.base().stream_id == resolved_stream_id)
                })
        })
        .or_else(|| {
            stream_entries
                .iter()
                .max_by_key(|e| e.base().seq)
                .map(|e| e.base().id.as_str())
        });

    let has_parent_links = stream_entries
        .iter()
        .any(|e| e.base().parent_id.is_some() || e.base().logical_parent_id.is_some());

    let mut ordered_refs: Vec<&SessionEntry> = Vec::new();
    if let Some(leaf) = leaf_id {
        if has_parent_links {
            let mut visited = BTreeSet::new();
            let mut cursor = Some(leaf);
            while let Some(curr_id) = cursor {
                if !visited.insert(curr_id) {
                    return Err(Error::conflict(
                        "BRANCH_CYCLE_DETECTED",
                        format!("cycle detected while traversing branch at entry '{curr_id}'"),
                    ));
                }
                let Some(entry) = by_id.get(curr_id).copied() else {
                    break;
                };
                ordered_refs.push(entry);
                let base = entry.base();
                cursor = base.parent_id.as_deref().or(if follow_logical_parents {
                    base.logical_parent_id.as_deref()
                } else {
                    None
                });
            }
            ordered_refs.reverse();
        } else {
            let mut sorted = stream_entries.clone();
            sorted.sort_by_key(|e| e.base().seq);
            let leaf_seq = by_id.get(leaf).map_or(u64::MAX, |e| e.base().seq);
            ordered_refs = sorted
                .into_iter()
                .filter(|e| e.base().seq <= leaf_seq)
                .collect();
        }
    }

    if !apply_context_edits {
        return Ok(ActiveBranchView {
            stream,
            entries: ordered_refs.into_iter().cloned().collect(),
            omitted_entry_ids: Vec::new(),
            replaced_entry_ids: Vec::new(),
        });
    }

    let mut omit_set = BTreeSet::new();
    let mut replacements: BTreeMap<String, Option<TextOrBlocks>> = BTreeMap::new();
    for entry in &stream_entries {
        if let SessionEntry::ContextEdit(edit) = entry {
            match edit.operation {
                ContextEditOperation::Omit => {
                    omit_set.insert(edit.target_entry_id.clone());
                }
                ContextEditOperation::Replace => {
                    replacements.insert(
                        edit.target_entry_id.clone(),
                        edit.replacement_content.clone(),
                    );
                }
                _ => {}
            }
        }
    }

    let mut result_entries = Vec::with_capacity(ordered_refs.len());
    let mut omitted_entry_ids = Vec::new();
    let mut replaced_entry_ids = Vec::new();
    for entry in ordered_refs {
        let eid = &entry.base().id;
        if omit_set.contains(eid) {
            omitted_entry_ids.push(eid.clone());
            continue;
        }
        if let Some(repl_opt) = replacements.get(eid) {
            let mut cloned = entry.clone();
            let new_blocks = match repl_opt {
                Some(TextOrBlocks::Text(s)) => vec![ContentBlock::Text(TextBlock {
                    text: s.clone(),
                    synthetic: Some(true),
                    ignored: None,
                })],
                Some(TextOrBlocks::Blocks(blocks)) => blocks.clone(),
                None => Vec::new(),
            };
            match &mut cloned {
                SessionEntry::UserMessage(u) => u.content = new_blocks,
                SessionEntry::AssistantMessage(a) => a.content = new_blocks,
                SessionEntry::ToolExecution(t) => t.content = Some(new_blocks),
                _ => {}
            }
            replaced_entry_ids.push(eid.clone());
            result_entries.push(cloned);
        } else {
            result_entries.push(entry.clone());
        }
    }

    Ok(ActiveBranchView {
        stream,
        entries: result_entries,
        omitted_entry_ids,
        replaced_entry_ids,
    })
}

/// Deduplicates incremental Claude Code assistant streaming fragments sharing `message_id`.
///
/// Retains the final fragment per `(stream_id, message_id)` semantically in `entries`,
/// updates parent links pointing to intermediate suppressed fragment IDs, and archives all
/// pre-deduplication records under `harness_state.claude-code.raw_line_archive`.
#[must_use]
pub fn normalize_claude_streaming_fragments(session: &AgentSession) -> AgentSession {
    let mut last_idx_for_msg: BTreeMap<(String, String), usize> = BTreeMap::new();
    let mut first_parent_for_msg: BTreeMap<(String, String), Option<String>> = BTreeMap::new();
    let mut ids_for_msg: BTreeMap<(String, String), BTreeSet<String>> = BTreeMap::new();

    for (idx, entry) in session.entries.iter().enumerate() {
        if let SessionEntry::AssistantMessage(msg) = entry
            && let Some(mid) = &msg.message_id
        {
            let key = (msg.base.stream_id.clone(), mid.clone());
            last_idx_for_msg.insert(key.clone(), idx);
            first_parent_for_msg
                .entry(key.clone())
                .or_insert_with(|| msg.base.parent_id.clone());
            ids_for_msg
                .entry(key)
                .or_default()
                .insert(msg.base.id.clone());
        }
    }

    let mut dropped_remap: BTreeMap<String, String> = BTreeMap::new();
    let mut archived_raw: Vec<Map<String, Value>> = Vec::new();
    let mut surviving_parent_override: BTreeMap<String, Option<String>> = BTreeMap::new();

    for (idx, entry) in session.entries.iter().enumerate() {
        if let SessionEntry::AssistantMessage(msg) = entry
            && let Some(mid) = &msg.message_id
        {
            let key = (msg.base.stream_id.clone(), mid.clone());
            if let Some(&final_idx) = last_idx_for_msg.get(&key) {
                let target_id = session.entries[final_idx].base().id.clone();
                if idx != final_idx {
                    dropped_remap.insert(msg.base.id.clone(), target_id);
                    if let Ok(Value::Object(raw_obj)) = serde_json::to_value(entry) {
                        archived_raw.push(raw_obj);
                    }
                } else if let Some(pid) = &msg.base.parent_id
                    && ids_for_msg.get(&key).is_some_and(|set| set.contains(pid))
                    && let Some(ext_parent) = first_parent_for_msg.get(&key)
                {
                    surviving_parent_override.insert(msg.base.id.clone(), ext_parent.clone());
                }
            }
        }
    }

    if dropped_remap.is_empty() {
        return session.clone();
    }

    let mut out = session.clone();
    let mut new_entries = Vec::with_capacity(session.entries.len() - dropped_remap.len());
    for entry in &out.entries {
        if dropped_remap.contains_key(&entry.base().id) {
            continue;
        }
        let mut cloned = entry.clone();
        if let Some(override_parent) = surviving_parent_override.get(&cloned.base().id) {
            cloned.base_mut().parent_id = override_parent.clone();
        } else if let Some(pid) = &cloned.base().parent_id
            && let Some(remapped) = dropped_remap.get(pid)
            && remapped != &cloned.base().id
        {
            cloned.base_mut().parent_id = Some(remapped.clone());
        }
        new_entries.push(cloned);
    }
    out.entries = new_entries;

    let hmap = out
        .harness_state
        .get_or_insert_with(HarnessStateMap::default);
    let cc = hmap
        .claude_code
        .get_or_insert_with(ClaudeCodeHarnessState::default);
    let existing = cc.raw_line_archive.get_or_insert_with(Vec::new);
    existing.extend(archived_raw);

    out
}

/// Filters or folds duplicate Codex `event_msg` entries annotated with `codex_ui_mirror = true`
/// when semantic projections exclude UI mirror duplicates, preserving originals unchanged.
#[must_use]
pub fn fold_codex_ui_mirrors(session: &AgentSession) -> Vec<SessionEntry> {
    session
        .entries
        .iter()
        .filter(|entry| {
            entry
                .base()
                .annotations
                .as_ref()
                .and_then(|m| m.get("codex_ui_mirror"))
                .and_then(Value::as_bool)
                != Some(true)
        })
        .cloned()
        .collect()
}
