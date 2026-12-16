//! Harness-specific auxiliary state structures preserved verbatim across round-trips.

use crate::names::{BuiltinHarness, is_valid_extension_harness_name};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

/// Either a string or structured JSON object item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StringOrObject {
    /// String token or reference.
    Text(String),
    /// Arbitrary JSON object record.
    Object(Map<String, Value>),
}

/// Either an integer or string database schema version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IntOrString {
    /// Numeric schema revision.
    Integer(i64),
    /// String schema tag.
    Text(String),
}

/// Either a JSON object or integer sequence marker on Kilo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ObjectOrInt {
    /// Sequence state object.
    Object(Map<String, Value>),
    /// Monotonic event sequence number.
    Integer(i64),
}

/// Auxiliary state preserved for OpenAI Codex (`harness_state.codex`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CodexHarnessState {
    /// Codex rollout identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rollout_id: Option<String>,
    /// True if stored as compressed `.jsonl.zst` archive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compressed_zst: Option<bool>,
    /// Persistence history mode (`save_all`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_mode: Option<String>,
    /// True if scoped under an authenticated account workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_scoped: Option<bool>,
    /// Creator user identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_user_id: Option<String>,
    /// Creator account identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub creator_account_id: Option<String>,
    /// Originating surface string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub originator: Option<String>,
    /// `state_5.sqlite` `threads` row snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_db_thread: Option<Map<String, Value>>,
    /// `thread_history_1.sqlite` projection metadata row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_history_projection_state: Option<Map<String, Value>>,
    /// Correlated rows from `session_index.jsonl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_index_entries: Option<Vec<Map<String, Value>>>,
}

/// Auxiliary state preserved for Claude Code (`harness_state.claude-code`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct ClaudeCodeHarnessState {
    /// Encoded `projects/<slug>` directory component.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_slug: Option<String>,
    /// Complete pre-deduplication JSONL lines archived for byte-exact round-trip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_line_archive: Option<Vec<Map<String, Value>>>,
    /// Correlated `sessions-index.json` entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sessions_index_entry: Option<Map<String, Value>>,
    /// Claude Desktop `local_<uuid>.json` sidecar manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_manifest: Option<Map<String, Value>>,
    /// Workflow manifests linked under `workflows/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow_manifests: Option<Vec<Map<String, Value>>>,
    /// Backup references or objects inside `file-history/`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_history_refs: Option<Vec<StringOrObject>>,
}

/// Auxiliary state preserved for Antigravity (`harness_state.agy`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AgyHarnessState {
    /// Antigravity app data root identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_data_dir: Option<String>,
    /// Originating surface identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    /// Trajectory metadata object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trajectory_meta: Option<Map<String, Value>>,
    /// Decoded row from `conversation_summaries.db`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_row: Option<Map<String, Value>>,
    /// Base64 raw Protobuf bytes of the summary record preserving omitted scalar defaults.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_summary_protobuf_b64: Option<String>,
    /// Preserved `gen_metadata` blobs or decoded maps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gen_metadata_blobs: Option<Vec<StringOrObject>>,
    /// Preserved `executor_metadata` blobs or decoded maps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executor_metadata_blobs: Option<Vec<StringOrObject>>,
    /// Preserved parent reference blobs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_references_blobs: Option<Vec<StringOrObject>>,
    /// Base64 raw `trajectory_metadata` wire payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trajectory_metadata_blob_b64: Option<String>,
    /// Battle-mode auxiliary blobs or maps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub battle_mode_infos_blobs: Option<Vec<StringOrObject>>,
    /// Contents of `annotations/<uuid>.pbtxt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation_title_pbtxt: Option<String>,
    /// True if imported from a mirror transcript lacking full DB wire steps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub has_truncated_mirror: Option<bool>,
}

/// Pi JSONL header format version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub enum PiHeaderVersion {
    /// Format version 1.
    V1 = 1,
    /// Format version 2.
    V2 = 2,
    /// Format version 3.
    V3 = 3,
}

/// Custom serializer/deserializer helper for Pi integer header versions (`1`, `2`, `3`).
mod pi_header_serde {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(val: &Option<u8>, s: S) -> Result<S::Ok, S::Error> {
        match val {
            Some(v) => s.serialize_u8(*v),
            None => s.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u8>, D::Error> {
        let opt = Option::<u8>::deserialize(d)?;
        match opt {
            Some(v @ 1..=3) => Ok(Some(v)),
            Some(other) => Err(serde::de::Error::custom(format!(
                "pi header_version must be 1, 2, or 3, got {other}"
            ))),
            None => Ok(None),
        }
    }
}

/// Auxiliary state preserved for Pi (`harness_state.pi`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct PiHarnessState {
    /// Pi header format revision (`1`, `2`, or `3`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "pi_header_serde"
    )]
    pub header_version: Option<u8>,
    /// Parent Pi session URI or path when forked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session: Option<String>,
    /// Multi-root forest root entry identifiers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_entry_ids: Option<Vec<String>>,
    /// Custom entry identifier carrying any lossless `TunnelEnvelope`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tunnel_custom_type: Option<String>,
}

/// Auxiliary state preserved for T3 Code (`harness_state.t3code`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct T3CodeHarnessState {
    /// SQLite schema version inside `statev2.sqlite`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_schema_version: Option<IntOrString>,
    /// T3 Code project identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Forked run IDs associated with this thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fork_run_ids: Option<Vec<String>>,
    /// Preserved CQRS `_runs` projection rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs: Option<Vec<Map<String, Value>>>,
    /// Preserved CQRS `_run_attempts` rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_attempts: Option<Vec<Map<String, Value>>>,
    /// Preserved CQRS `_nodes` rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nodes: Option<Vec<Map<String, Value>>>,
    /// Preserved `command_receipts` rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_receipts: Option<Vec<Map<String, Value>>>,
    /// Preserved `effect_outbox` rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect_outbox: Option<Vec<Map<String, Value>>>,
    /// Preserved projection metadata rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projection_metadata: Option<Vec<Map<String, Value>>>,
    /// Preserved `context_handoffs` rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_handoffs: Option<Vec<Map<String, Value>>>,
    /// Preserved `context_transfers` rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_transfers: Option<Vec<Map<String, Value>>>,
    /// Preserved raw `orchestration_v2_events` rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_events: Option<Vec<Map<String, Value>>>,
}

/// Snapshot of `.state/agents.json` for Strix (`StrixCoordinatorSnapshot`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StrixCoordinatorSnapshot {
    /// Per-agent status map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub statuses: Option<BTreeMap<String, String>>,
    /// Per-agent parent agent ID map (`null` for root).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_of: Option<BTreeMap<String, Option<String>>>,
    /// Per-agent display names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub names: Option<BTreeMap<String, String>>,
    /// Per-agent arbitrary coordinator metadata maps.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BTreeMap<String, Map<String, Value>>>,
    /// Per-agent pending mailbox message counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_counts: Option<BTreeMap<String, u64>>,
    /// Per-agent recovery attempt counters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery_counts: Option<BTreeMap<String, u64>>,
    /// Per-agent idle resume counters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_resume_counts: Option<BTreeMap<String, u64>>,
    /// Per-agent wait kind map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_kinds: Option<BTreeMap<String, String>>,
    /// Per-agent buffered mailbox arrays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailboxes: Option<BTreeMap<String, Vec<Map<String, Value>>>>,
    /// Per-agent last error messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub errors: Option<BTreeMap<String, String>>,
    /// True if coordinator halted on budget exhaustion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_stopped: Option<bool>,
    /// True if reserve threshold stopped execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve_stopped: Option<bool>,
    /// True if paused on soft budget limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_paused: Option<bool>,
    /// True if operator explicitly paused the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_paused: Option<bool>,
    /// True if held by operator gate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator_hold: Option<bool>,
    /// Human-readable pause reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_reason: Option<String>,
    /// Detailed pause explanation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pause_detail: Option<String>,
}

/// Auxiliary state preserved for Strix (`harness_state.strix`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StrixHarnessState {
    /// Strix run identifier (`./strix_runs/<run_name>`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_name: Option<String>,
    /// Target descriptors from `run.json`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub targets_info: Option<Vec<Map<String, Value>>>,
    /// Original user instruction text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_instruction: Option<String>,
    /// Coordinator `.state/agents.json` snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_snapshot: Option<StrixCoordinatorSnapshot>,
    /// SHA-256 hash suffix for `~/.strix/approval-history/<hash>.jsonl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_history_path_hash: Option<String>,
    /// Observed count of destructive in-place `clear_session()` compactions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_compaction_count: Option<u64>,
}

/// Auxiliary state preserved for Kilo (`harness_state.kilo`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct KiloHarnessState {
    /// Database channel identifier (stable, beta, local).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_channel: Option<String>,
    /// Kilo project row record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_record: Option<Map<String, Value>>,
    /// V1 `message` rows preserved alongside V2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v1_raw_messages: Option<Vec<Map<String, Value>>>,
    /// V1 `part` rows preserved alongside V2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v1_raw_parts: Option<Vec<Map<String, Value>>>,
    /// V2 `session_context_epoch` row snapshot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v2_context_epoch: Option<Map<String, Value>>,
    /// Queued or steered pending inputs (`session_input`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_inputs: Option<Vec<Map<String, Value>>>,
    /// Event sequence watermark or metadata object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_sequence: Option<ObjectOrInt>,
    /// Preserved raw `event` table rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_events: Option<Vec<Map<String, Value>>>,
    /// Pre-SQLite legacy persistence format tag if migrated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_source_format: Option<String>,
}

/// Keyed container holding typed auxiliary state for built-in and extension harnesses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct HarnessStateMap {
    /// OpenAI Codex auxiliary state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex: Option<CodexHarnessState>,
    /// Claude Code auxiliary state.
    #[serde(
        rename = "claude-code",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub claude_code: Option<ClaudeCodeHarnessState>,
    /// Antigravity (`agy`) auxiliary state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy: Option<AgyHarnessState>,
    /// Pi auxiliary state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi: Option<PiHarnessState>,
    /// T3 Code auxiliary state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t3code: Option<T3CodeHarnessState>,
    /// Strix auxiliary state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strix: Option<StrixHarnessState>,
    /// Kilo auxiliary state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kilo: Option<KiloHarnessState>,
    /// Extension map for generic custom harnesses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom: Option<Map<String, Value>>,
    /// Extension-namespaced harness states (`x-*` or `<domain>:<slug>`) bound via `#extHarnessStateMap`.
    #[serde(flatten)]
    pub extensions: BTreeMap<String, Value>,
}

impl HarnessStateMap {
    /// Returns any flattened extension keys that do not match the reserved
    /// extension harness namespace syntax or collide with a built-in harness key.
    #[must_use]
    pub fn invalid_extension_keys(&self) -> Vec<&str> {
        self.extensions
            .keys()
            .filter(|k| {
                BuiltinHarness::from_str_opt(k).is_some() || !is_valid_extension_harness_name(k)
            })
            .map(String::as_str)
            .collect()
    }
}
