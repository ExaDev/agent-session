//! Sans-I/O T3 Code (`t3code`) SQLite CQRS event-sourcing codec (`decode_t3code` / `encode_t3code`),
//! deduplicating `_provider_threads` bindings, projecting orchestration nodes into streams,
//! preserving CQRS side-tables verbatim, and supporting `agent-session.envelope.v1` hub tunneling.

use crate::tools::{builtin_native_to_canonical, canonical_tool_to_native};
use crate::types::{CodecDecodeOutput, CodecEncodeOutput, extract_tunneled_session_for};
use agent_session_core::{LowerOptions, lower_session};
use agent_session_schema::{
    ActiveState, AgentSession, AssistantMessageEntry, BuiltinHarness, CANONICAL_SESSION_SCHEMA_ID,
    CanonicalToolName, CheckpointEntry, CheckpointFileChange, CheckpointKind, ContentBlock,
    CustomData, CustomEntry, EntryBase, EntryOrigin, Error, ExecutionStream, ExtensionRegistry,
    FidelityMode, FidelityReport, GitInfo, HarnessName, HarnessStateMap, ModelRef, PlanEntry,
    PlanFormat, ProviderBinding, ResourceLimits, SPEC_VERSION, SessionEntry, SessionMetadata,
    SessionOrigin, StreamKind, StreamStatus, SystemEventEntry, T3CodeHarnessState,
    TUNNEL_ENVELOPE_CUSTOM_TYPE, TextBlock, ToolExecutionEntry, ToolExecutionStatus,
    TunnelEnvelope, UserMessageDelivery, UserMessageEntry, UserMessageSource, WorkspaceInfo,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// In-memory T3 Code CQRS snapshot bundle decoupled from SQLite I/O.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct T3CodeNativeBundle {
    /// T3 Code thread identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// Native SQLite path (`~/.t3/userdata/statev2.sqlite`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Workspace working directory fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Optional thread title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional T3 Code desktop version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness_version: Option<String>,
    /// SQLite schema version (`db_schema_version`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_schema_version: Option<u64>,
    /// T3 project identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_id: Option<String>,
    /// Optional Git metadata for the workspace.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_git: Option<GitInfo>,
    /// Ordered orchestration fork/run identifiers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fork_run_ids: Vec<String>,
    /// Raw `runs` table rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<Map<String, Value>>,
    /// Raw `run_attempts` table rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub run_attempts: Vec<Map<String, Value>>,
    /// Raw orchestration node rows projected into [`ExecutionStream`] entries.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<Map<String, Value>>,
    /// Raw `_provider_threads` rows (deduplicated into `session.provider_bindings`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_threads: Vec<Map<String, Value>>,
    /// Projection `orchestration_v2_projection_messages` rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub messages: Vec<Map<String, Value>>,
    /// Projection `orchestration_v2_projection_plans` rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plans: Vec<Map<String, Value>>,
    /// Projection `orchestration_v2_projection_turn_items` rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub turn_items: Vec<Map<String, Value>>,
    /// Snapshot diff blob rows (`checkpoint_diff_blobs`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub checkpoint_diff_blobs: Vec<Map<String, Value>>,
    /// Idempotent command receipts side-table rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command_receipts: Vec<Map<String, Value>>,
    /// Effect outbox side-table rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub effect_outbox: Vec<Map<String, Value>>,
    /// Projection cursor metadata rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projection_metadata: Vec<Map<String, Value>>,
    /// Portable context handoff rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_handoffs: Vec<Map<String, Value>>,
    /// Context transfer rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_transfers: Vec<Map<String, Value>>,
    /// Raw CQRS `orchestration_v2_events` rows (may include `agent-session.envelope.v1`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<Map<String, Value>>,
}

fn provider_harness_name(provider: &str) -> HarnessName {
    match provider {
        "codex" => HarnessName::Builtin(BuiltinHarness::Codex),
        "claude" | "claudeCode" | "claude-code" => HarnessName::Builtin(BuiltinHarness::ClaudeCode),
        "agy" | "antigravity" => HarnessName::Builtin(BuiltinHarness::Agy),
        "pi" => HarnessName::Builtin(BuiltinHarness::Pi),
        "strix" => HarnessName::Builtin(BuiltinHarness::Strix),
        "kilo" => HarnessName::Builtin(BuiltinHarness::Kilo),
        "t3code" => HarnessName::Builtin(BuiltinHarness::T3Code),
        _ => HarnessName::Builtin(BuiltinHarness::Custom),
    }
}

fn deduplicate_provider_threads(rows: &[Map<String, Value>]) -> Vec<ProviderBinding> {
    let mut deduped: BTreeMap<(String, String), ProviderBinding> = BTreeMap::new();
    for row in rows {
        let provider = row
            .get("provider")
            .and_then(Value::as_str)
            .unwrap_or("codex")
            .to_owned();
        let thread_id = row
            .get("provider_thread_id")
            .or_else(|| row.get("thread_id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let model = row.get("model").and_then(|m| {
            serde_json::from_value::<ModelRef>(m.clone())
                .ok()
                .or_else(|| {
                    m.as_str().map(|id| ModelRef {
                        provider: None,
                        model_id: id.to_owned(),
                        variant: None,
                        display_name: None,
                    })
                })
        });
        let binding = ProviderBinding {
            harness: row
                .get("harness")
                .and_then(Value::as_str)
                .map(provider_harness_name)
                .unwrap_or_else(|| provider_harness_name(&provider)),
            provider: Some(provider.clone()),
            driver: row.get("driver").and_then(Value::as_str).map(str::to_owned),
            provider_instance_id: row
                .get("provider_instance_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            provider_session_id: row
                .get("provider_session_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            provider_thread_id: if thread_id.is_empty() {
                None
            } else {
                Some(thread_id.clone())
            },
            status: row.get("status").and_then(Value::as_str).map(str::to_owned),
            model,
            updated_at: row
                .get("updated_at")
                .and_then(Value::as_str)
                .map(str::to_owned),
            raw_metadata: None,
        };
        deduped.insert((provider, thread_id), binding);
    }
    deduped.into_values().collect()
}

fn t3_origin(native_type: &str, row: &Map<String, Value>, fallback_id: &str) -> EntryOrigin {
    let native_id = row
        .get("id")
        .or_else(|| row.get("message_id"))
        .or_else(|| row.get("plan_id"))
        .or_else(|| row.get("turn_item_id"))
        .or_else(|| row.get("checkpoint_id"))
        .or_else(|| row.get("event_id"))
        .and_then(Value::as_str)
        .unwrap_or(fallback_id)
        .to_owned();
    let native_seq = row
        .get("sequence")
        .or_else(|| row.get("native_seq"))
        .or_else(|| row.get("seq"))
        .and_then(Value::as_i64);
    EntryOrigin {
        harness: HarnessName::Builtin(BuiltinHarness::T3Code),
        native_id: Some(native_id),
        native_type: Some(native_type.to_owned()),
        native_stream_id: row
            .get("stream_id")
            .and_then(Value::as_str)
            .map(str::to_owned),
        native_seq,
        raw: Some(Value::Object(row.clone())),
        raw_protobuf_b64: None,
        extra_fields: None,
    }
}

/// Decodes a [`T3CodeNativeBundle`] into a canonical [`AgentSession`].
///
/// Deduplicates `_provider_threads` into [`ProviderBinding`] records, projects orchestration nodes
/// to [`ExecutionStream`]s, preserves all CQRS tables verbatim in [`T3CodeHarnessState`], and
/// decodes `agent-session.envelope.v1` tunnel events in `events`.
pub fn decode_t3code(
    bundle: &T3CodeNativeBundle,
    _limits: &ResourceLimits,
) -> Result<CodecDecodeOutput, Error> {
    let fallback_ts = "1970-01-01T00:00:00Z";
    let mut raw_entries: Vec<(i64, usize, SessionEntry)> = Vec::new();
    let mut latest_model: Option<ModelRef> = None;

    for (idx, row) in bundle.messages.iter().enumerate() {
        let role = row.get("role").and_then(Value::as_str).unwrap_or("user");
        let fallback_id = format!("msg_{idx}");
        let origin = t3_origin("orchestration_v2_projection_messages", row, &fallback_id);
        let sort_key = origin
            .native_seq
            .unwrap_or(i64::try_from(idx).unwrap_or(i64::MAX));
        let ts = row
            .get("timestamp")
            .or_else(|| row.get("created_at"))
            .and_then(Value::as_str)
            .unwrap_or(fallback_ts)
            .to_owned();
        let stream_id = row
            .get("stream_id")
            .and_then(Value::as_str)
            .unwrap_or("main")
            .to_owned();
        let text = row
            .get("text")
            .or_else(|| row.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let base = EntryBase {
            id: format!("t3-msg-{idx}"),
            stream_id,
            seq: u64::try_from(idx).unwrap_or(u64::MAX),
            parent_id: None,
            logical_parent_id: None,
            timestamp: ts,
            completed_at: None,
            origin,
            annotations: None,
        };
        let entry = if role == "assistant" {
            let model = row.get("model").and_then(|m| {
                serde_json::from_value::<ModelRef>(m.clone())
                    .ok()
                    .or_else(|| {
                        m.as_str().map(|id| ModelRef {
                            provider: None,
                            model_id: id.to_owned(),
                            variant: None,
                            display_name: None,
                        })
                    })
            });
            if model.is_some() {
                latest_model = model.clone();
            }
            SessionEntry::AssistantMessage(AssistantMessageEntry {
                base,
                content: vec![ContentBlock::Text(TextBlock {
                    text,
                    synthetic: None,
                    ignored: None,
                })],
                message_id: row
                    .get("message_id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                model,
                thinking_level: None,
                stop_reason: row
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                usage: None,
                synthetic: None,
                error: None,
                snapshot_ref: None,
            })
        } else {
            SessionEntry::UserMessage(UserMessageEntry {
                base,
                content: vec![ContentBlock::Text(TextBlock {
                    text,
                    synthetic: None,
                    ignored: None,
                })],
                source: Some(UserMessageSource::Human),
                delivery: Some(UserMessageDelivery::Immediate),
                prompt_id: None,
                xml_envelope: None,
                attachments: None,
            })
        };
        raw_entries.push((sort_key, raw_entries.len(), entry));
    }

    for (idx, row) in bundle.plans.iter().enumerate() {
        let fallback_id = format!("plan_{idx}");
        let origin = t3_origin("orchestration_v2_projection_plans", row, &fallback_id);
        let sort_key = origin
            .native_seq
            .unwrap_or(i64::try_from(raw_entries.len()).unwrap_or(i64::MAX));
        let status_str = row.get("status").and_then(Value::as_str).unwrap_or("draft");
        let status = serde_json::from_value(Value::String(status_str.to_owned()))
            .map_err(|e| Error::codec("T3_PLAN_STATUS_ERR", format!("invalid plan status: {e}")))?;
        let fmt_str = row
            .get("format")
            .and_then(Value::as_str)
            .unwrap_or("markdown");
        let format: PlanFormat = serde_json::from_value(Value::String(fmt_str.to_owned()))
            .map_err(|e| Error::codec("T3_PLAN_FORMAT_ERR", format!("invalid plan format: {e}")))?;
        let entry = SessionEntry::Plan(PlanEntry {
            base: EntryBase {
                id: format!("t3-plan-{idx}"),
                stream_id: row
                    .get("stream_id")
                    .and_then(Value::as_str)
                    .unwrap_or("main")
                    .to_owned(),
                seq: 0,
                parent_id: None,
                logical_parent_id: None,
                timestamp: row
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback_ts)
                    .to_owned(),
                completed_at: None,
                origin,
                annotations: None,
            },
            plan_id: row
                .get("plan_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            title: row.get("title").and_then(Value::as_str).map(str::to_owned),
            status,
            format,
            content: row
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_owned),
            items: row
                .get("items")
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
        });
        raw_entries.push((sort_key, raw_entries.len(), entry));
    }

    for (idx, row) in bundle.turn_items.iter().enumerate() {
        let fallback_id = format!("ti_{idx}");
        let origin = t3_origin("orchestration_v2_projection_turn_items", row, &fallback_id);
        let sort_key = origin
            .native_seq
            .unwrap_or(i64::try_from(raw_entries.len()).unwrap_or(i64::MAX));
        let tool_name = row
            .get("tool_name")
            .and_then(Value::as_str)
            .unwrap_or("edit_file")
            .to_owned();
        let canonical_tool = builtin_native_to_canonical(BuiltinHarness::T3Code, &tool_name)
            .map(CanonicalToolName::Builtin);
        let is_err = row.get("is_error").and_then(Value::as_bool);
        let output = row
            .get("output")
            .or_else(|| row.get("content"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let entry = SessionEntry::ToolExecution(ToolExecutionEntry {
            base: EntryBase {
                id: format!("t3-ti-{idx}"),
                stream_id: row
                    .get("stream_id")
                    .and_then(Value::as_str)
                    .unwrap_or("main")
                    .to_owned(),
                seq: 0,
                parent_id: None,
                logical_parent_id: None,
                timestamp: row
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback_ts)
                    .to_owned(),
                completed_at: None,
                origin,
                annotations: None,
            },
            call_id: row
                .get("call_id")
                .or_else(|| row.get("turn_item_id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            tool_name,
            canonical_tool,
            source_assistant_entry_id: None,
            status: if is_err == Some(true) {
                ToolExecutionStatus::Error
            } else {
                ToolExecutionStatus::Completed
            },
            arguments: row.get("arguments").and_then(Value::as_object).cloned(),
            arguments_raw: None,
            is_error: is_err,
            content: Some(vec![ContentBlock::Text(TextBlock {
                text: output,
                synthetic: None,
                ignored: None,
            })]),
            structured_output: None,
            duration_ms: None,
            server_name: None,
        });
        raw_entries.push((sort_key, raw_entries.len(), entry));
    }

    for (idx, row) in bundle.checkpoint_diff_blobs.iter().enumerate() {
        let fallback_id = format!("chk_{idx}");
        let origin = t3_origin("checkpoint_diff_blobs", row, &fallback_id);
        let sort_key = origin
            .native_seq
            .unwrap_or(i64::try_from(raw_entries.len()).unwrap_or(i64::MAX));
        let files = row
            .get("files")
            .and_then(|v| serde_json::from_value::<Vec<CheckpointFileChange>>(v.clone()).ok());
        let entry = SessionEntry::Checkpoint(CheckpointEntry {
            base: EntryBase {
                id: format!("t3-chk-{idx}"),
                stream_id: row
                    .get("stream_id")
                    .and_then(Value::as_str)
                    .unwrap_or("main")
                    .to_owned(),
                seq: 0,
                parent_id: None,
                logical_parent_id: None,
                timestamp: row
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback_ts)
                    .to_owned(),
                completed_at: None,
                origin,
                annotations: None,
            },
            checkpoint_id: row
                .get("checkpoint_id")
                .and_then(Value::as_str)
                .unwrap_or(&fallback_id)
                .to_owned(),
            scope_id: row
                .get("scope_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            parent_checkpoint_id: None,
            checkpoint_kind: CheckpointKind::DiffBlob,
            git_ref: None,
            from_seq: row.get("from_seq").and_then(Value::as_u64),
            to_seq: row.get("to_seq").and_then(Value::as_u64),
            workspace_restore_status: None,
            diff_text: row
                .get("diff_text")
                .and_then(Value::as_str)
                .map(str::to_owned),
            files,
        });
        raw_entries.push((sort_key, raw_entries.len(), entry));
    }

    for (idx, row) in bundle.events.iter().enumerate() {
        let fallback_id = format!("evt_{idx}");
        let origin = t3_origin("orchestration_v2_events", row, &fallback_id);
        let sort_key = origin
            .native_seq
            .unwrap_or(i64::try_from(raw_entries.len()).unwrap_or(i64::MAX));
        let event_type = row
            .get("event_type")
            .or_else(|| row.get("subtype"))
            .and_then(Value::as_str)
            .unwrap_or("event");
        let ts = row
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or(fallback_ts)
            .to_owned();
        let base = EntryBase {
            id: format!("t3-evt-{idx}"),
            stream_id: row
                .get("stream_id")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_owned(),
            seq: 0,
            parent_id: None,
            logical_parent_id: None,
            timestamp: ts,
            completed_at: None,
            origin,
            annotations: None,
        };
        let entry = if event_type == TUNNEL_ENVELOPE_CUSTOM_TYPE {
            let data = row
                .get("data")
                .or_else(|| row.get("payload"))
                .and_then(|v| {
                    serde_json::from_value::<TunnelEnvelope>(v.clone())
                        .ok()
                        .map(|env| CustomData::Tunnel(Box::new(env)))
                        .or_else(|| Some(CustomData::Json(v.clone())))
                });
            SessionEntry::Custom(CustomEntry {
                base,
                custom_type: TUNNEL_ENVELOPE_CUSTOM_TYPE.to_owned(),
                participates_in_context: false,
                display: Some(false),
                content: None,
                data,
            })
        } else {
            SessionEntry::SystemEvent(SystemEventEntry {
                base,
                subtype: event_type.to_owned(),
                level: Some("info".to_owned()),
                message: row
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                duration_ms: None,
                error: None,
                data: row.get("data").and_then(Value::as_object).cloned(),
            })
        };
        raw_entries.push((sort_key, raw_entries.len(), entry));
    }

    raw_entries.sort_by_key(|(seq_key, insertion, _)| (*seq_key, *insertion));

    let mut entries = Vec::with_capacity(raw_entries.len());
    let mut prev_by_stream: BTreeMap<String, String> = BTreeMap::new();
    for (pos, (_, _, mut entry)) in raw_entries.into_iter().enumerate() {
        let stream_id = entry.base().stream_id.clone();
        entry.base_mut().id = format!("t3-ent-{pos}");
        entry.base_mut().seq = u64::try_from(pos).unwrap_or(u64::MAX);
        entry.base_mut().parent_id = prev_by_stream.get(&stream_id).cloned();
        prev_by_stream.insert(stream_id, entry.base().id.clone());
        entries.push(entry);
    }

    let main_leaf = prev_by_stream.get("main").cloned();
    let mut streams = vec![ExecutionStream {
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
        status: Some(StreamStatus::Idle),
        wait_kind: None,
        active_leaf_id: main_leaf.clone(),
        model: latest_model.clone(),
        fork_lineage: None,
        raw_metadata: None,
    }];

    for node in &bundle.nodes {
        let Some(node_id) = node.get("node_id").and_then(Value::as_str) else {
            continue;
        };
        if node_id == "node_root" {
            continue;
        }
        let status = node
            .get("status")
            .and_then(Value::as_str)
            .and_then(|s| serde_json::from_value::<StreamStatus>(Value::String(s.to_owned())).ok());
        streams.push(ExecutionStream {
            id: node_id.to_owned(),
            kind: StreamKind::OrchestrationNode,
            parent_stream_id: Some(
                node.get("parent_stream_id")
                    .and_then(Value::as_str)
                    .unwrap_or("main")
                    .to_owned(),
            ),
            spawned_by_entry_id: node
                .get("spawned_by_entry_id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            spawned_by_tool_call_id: None,
            depth: Some(1),
            name: node.get("name").and_then(Value::as_str).map(str::to_owned),
            role: node
                .get("role")
                .or_else(|| node.get("provider"))
                .and_then(Value::as_str)
                .map(str::to_owned),
            nickname: None,
            agent_path: None,
            status,
            wait_kind: None,
            active_leaf_id: prev_by_stream.get(node_id).cloned(),
            model: None,
            fork_lineage: None,
            raw_metadata: Some(node.clone()),
        });
    }

    let bindings = deduplicate_provider_threads(&bundle.provider_threads);
    let thread_id = bundle
        .thread_id
        .clone()
        .unwrap_or_else(|| "thr_unknown".to_owned());
    let cwd = bundle.cwd.clone().unwrap_or_else(|| "/".to_owned());
    let created_at = entries
        .first()
        .map_or_else(|| fallback_ts.to_owned(), |e| e.base().timestamp.clone());
    let updated_at = entries.last().map(|e| e.base().timestamp.clone());

    let db_schema_version = bundle
        .db_schema_version
        .and_then(|v| serde_json::from_value(Value::from(v)).ok());

    let t3_state = T3CodeHarnessState {
        db_schema_version,
        project_id: bundle.project_id.clone(),
        fork_run_ids: if bundle.fork_run_ids.is_empty() {
            None
        } else {
            Some(bundle.fork_run_ids.clone())
        },
        runs: if bundle.runs.is_empty() {
            None
        } else {
            Some(bundle.runs.clone())
        },
        run_attempts: if bundle.run_attempts.is_empty() {
            None
        } else {
            Some(bundle.run_attempts.clone())
        },
        nodes: if bundle.nodes.is_empty() {
            None
        } else {
            Some(bundle.nodes.clone())
        },
        command_receipts: if bundle.command_receipts.is_empty() {
            None
        } else {
            Some(bundle.command_receipts.clone())
        },
        effect_outbox: if bundle.effect_outbox.is_empty() {
            None
        } else {
            Some(bundle.effect_outbox.clone())
        },
        projection_metadata: if bundle.projection_metadata.is_empty() {
            None
        } else {
            Some(bundle.projection_metadata.clone())
        },
        context_handoffs: if bundle.context_handoffs.is_empty() {
            None
        } else {
            Some(bundle.context_handoffs.clone())
        },
        context_transfers: if bundle.context_transfers.is_empty() {
            None
        } else {
            Some(bundle.context_transfers.clone())
        },
        raw_events: if bundle.events.is_empty() {
            None
        } else {
            Some(bundle.events.clone())
        },
    };

    let session = AgentSession {
        schema_uri: Some(CANONICAL_SESSION_SCHEMA_ID.to_owned()),
        spec_version: SPEC_VERSION.to_owned(),
        extensions: None,
        session: SessionMetadata {
            id: format!("as-t3-{thread_id}"),
            title: bundle.title.clone(),
            slug: None,
            created_at,
            updated_at,
            archived_at: None,
            workspace: WorkspaceInfo {
                cwd: cwd.clone(),
                roots: Some(vec![cwd]),
                project_id: bundle.project_id.clone(),
                git: bundle.workspace_git.clone(),
                sandboxes: None,
            },
            origin: SessionOrigin {
                harness: HarnessName::Builtin(BuiltinHarness::T3Code),
                harness_version: bundle.harness_version.clone(),
                schema_version: Some("orchestration-v2".to_owned()),
                surface: Some("desktop".to_owned()),
                native_session_id: Some(thread_id),
                native_path: bundle.native_path.clone(),
                parent_session_ref: None,
                raw_metadata: None,
            },
            active_state: Some(ActiveState {
                active_stream_id: Some("main".to_owned()),
                active_leaf_id: main_leaf,
                model: latest_model,
                ..Default::default()
            }),
            usage_totals: None,
            provider_bindings: if bindings.is_empty() {
                None
            } else {
                Some(bindings)
            },
            sync_cursors: None,
        },
        streams,
        entries,
        artifacts: None,
        harness_state: Some(HarnessStateMap {
            t3code: Some(t3_state),
            ..Default::default()
        }),
        fidelity_report: Some(FidelityReport {
            source_harness: Some(HarnessName::Builtin(BuiltinHarness::T3Code)),
            target_harness: None,
            lossless: true,
            mode: Some(FidelityMode::SameHarness),
            degradations: Vec::new(),
        }),
    };

    Ok(CodecDecodeOutput {
        session,
        incomplete_tail: None,
    })
}

fn binding_to_row(binding: &ProviderBinding) -> Map<String, Value> {
    let mut row = Map::new();
    row.insert(
        "harness".to_owned(),
        Value::String(binding.harness.as_str().to_owned()),
    );
    if let Some(p) = &binding.provider {
        row.insert("provider".to_owned(), Value::String(p.clone()));
    }
    if let Some(d) = &binding.driver {
        row.insert("driver".to_owned(), Value::String(d.clone()));
    }
    if let Some(id) = &binding.provider_instance_id {
        row.insert("provider_instance_id".to_owned(), Value::String(id.clone()));
    }
    if let Some(sid) = &binding.provider_session_id {
        row.insert("provider_session_id".to_owned(), Value::String(sid.clone()));
    }
    if let Some(tid) = &binding.provider_thread_id {
        row.insert("provider_thread_id".to_owned(), Value::String(tid.clone()));
    }
    if let Some(st) = &binding.status {
        row.insert("status".to_owned(), Value::String(st.clone()));
    }
    if let Some(m) = &binding.model
        && let Ok(v) = serde_json::to_value(m)
    {
        row.insert("model".to_owned(), v);
    }
    if let Some(u) = &binding.updated_at {
        row.insert("updated_at".to_owned(), Value::String(u.clone()));
    }
    row
}

/// Encodes a canonical [`AgentSession`] into a [`T3CodeNativeBundle`], unwrapping any tunneled
/// source session, replaying exact T3 CQRS rows on same-harness round-trips, and emitting
/// `orchestration_v2_events` envelopes when acting as a lossless hub.
pub fn encode_t3code(
    session: &AgentSession,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<T3CodeNativeBundle>, Error> {
    let t3_harness = HarnessName::Builtin(BuiltinHarness::T3Code);
    let (working, mut report) =
        if let Some(recovered) = extract_tunneled_session_for(session, &t3_harness, limits)? {
            let rep = FidelityReport {
                source_harness: Some(t3_harness.clone()),
                target_harness: Some(t3_harness.clone()),
                lossless: true,
                mode: Some(FidelityMode::Tunneled),
                degradations: Vec::new(),
            };
            (recovered, rep)
        } else {
            let mut opts = options.clone();
            opts.target_harness = t3_harness.clone();
            lower_session(session, &opts, registry)?
        };
    report.target_harness = Some(t3_harness.clone());

    let state = working
        .harness_state
        .as_ref()
        .and_then(|hs| hs.t3code.clone())
        .unwrap_or_default();

    let mut call_args_by_id: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut exec_call_ids: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for entry in &working.entries {
        match entry {
            SessionEntry::AssistantMessage(a) => {
                for block in &a.content {
                    if let ContentBlock::ToolCall(tc) = block
                        && let (Some(cid), Some(args)) = (&tc.call_id, &tc.arguments)
                    {
                        call_args_by_id
                            .entry(cid.clone())
                            .or_insert_with(|| args.clone());
                    }
                }
            }
            SessionEntry::ToolExecution(te) => {
                if let Some(cid) = &te.call_id {
                    exec_call_ids.insert(cid.clone());
                }
            }
            _ => {}
        }
    }

    let mut messages = Vec::new();
    let mut plans = Vec::new();
    let mut turn_items = Vec::new();
    let mut checkpoint_diff_blobs = Vec::new();
    let mut events = Vec::new();

    for (idx, entry) in working.entries.iter().enumerate() {
        let base = entry.base();
        let seq_num = i64::try_from(idx + 1).unwrap_or(i64::MAX);
        if base.origin.harness == t3_harness
            && let Some(Value::Object(raw_obj)) = &base.origin.raw
        {
            match base.origin.native_type.as_deref() {
                Some("orchestration_v2_projection_messages") => messages.push(raw_obj.clone()),
                Some("orchestration_v2_projection_plans") => plans.push(raw_obj.clone()),
                Some("orchestration_v2_projection_turn_items") => turn_items.push(raw_obj.clone()),
                Some("checkpoint_diff_blobs") => checkpoint_diff_blobs.push(raw_obj.clone()),
                _ => events.push(raw_obj.clone()),
            }
            continue;
        }

        match entry {
            SessionEntry::UserMessage(u) => {
                let text = u
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut row = Map::new();
                row.insert("id".to_owned(), Value::String(base.id.clone()));
                row.insert("role".to_owned(), Value::String("user".to_owned()));
                row.insert("text".to_owned(), Value::String(text));
                row.insert(
                    "timestamp".to_owned(),
                    Value::String(base.timestamp.clone()),
                );
                row.insert("sequence".to_owned(), Value::from(seq_num));
                messages.push(row);
            }
            SessionEntry::AssistantMessage(a) => {
                let text = a
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let mut row = Map::new();
                row.insert("id".to_owned(), Value::String(base.id.clone()));
                row.insert("role".to_owned(), Value::String("assistant".to_owned()));
                row.insert("text".to_owned(), Value::String(text));
                row.insert(
                    "timestamp".to_owned(),
                    Value::String(base.timestamp.clone()),
                );
                row.insert("sequence".to_owned(), Value::from(seq_num));
                if let Some(m) = &a.model
                    && let Ok(mv) = serde_json::to_value(m)
                {
                    row.insert("model".to_owned(), mv);
                }
                messages.push(row);

                for (tc_idx, block) in a.content.iter().enumerate() {
                    let ContentBlock::ToolCall(tc) = block else {
                        continue;
                    };
                    if tc
                        .call_id
                        .as_ref()
                        .is_some_and(|cid| exec_call_ids.contains(cid))
                    {
                        continue;
                    }
                    let native_name = tc
                        .canonical_tool
                        .as_ref()
                        .and_then(|c| canonical_tool_to_native(&t3_harness, c, None))
                        .unwrap_or_else(|| tc.name.clone());
                    let mut ti_row = Map::new();
                    ti_row.insert(
                        "turn_item_id".to_owned(),
                        Value::String(
                            tc.call_id
                                .clone()
                                .unwrap_or_else(|| format!("{}-tc-{tc_idx}", base.id)),
                        ),
                    );
                    ti_row.insert("tool_name".to_owned(), Value::String(native_name));
                    if let Some(args) = &tc.arguments {
                        ti_row.insert("arguments".to_owned(), Value::Object(args.clone()));
                    }
                    ti_row.insert(
                        "timestamp".to_owned(),
                        Value::String(base.timestamp.clone()),
                    );
                    ti_row.insert("sequence".to_owned(), Value::from(seq_num));
                    turn_items.push(ti_row);
                }
            }
            SessionEntry::Plan(p) => {
                let mut row = Map::new();
                row.insert(
                    "plan_id".to_owned(),
                    Value::String(p.plan_id.clone().unwrap_or_else(|| base.id.clone())),
                );
                row.insert(
                    "content".to_owned(),
                    Value::String(p.content.clone().unwrap_or_default()),
                );
                row.insert(
                    "timestamp".to_owned(),
                    Value::String(base.timestamp.clone()),
                );
                row.insert("sequence".to_owned(), Value::from(seq_num));
                plans.push(row);
            }
            SessionEntry::ToolExecution(te) => {
                let native_name = te
                    .canonical_tool
                    .as_ref()
                    .and_then(|c| canonical_tool_to_native(&t3_harness, c, None))
                    .unwrap_or_else(|| te.tool_name.clone());
                let out_txt = te
                    .content
                    .as_ref()
                    .map(|c| {
                        c.iter()
                            .filter_map(|b| match b {
                                ContentBlock::Text(t) => Some(t.text.as_str()),
                                _ => None,
                            })
                            .collect::<Vec<_>>()
                            .join("\n")
                    })
                    .unwrap_or_default();
                let mut row = Map::new();
                row.insert(
                    "turn_item_id".to_owned(),
                    Value::String(te.call_id.clone().unwrap_or_else(|| base.id.clone())),
                );
                row.insert("tool_name".to_owned(), Value::String(native_name));
                row.insert("output".to_owned(), Value::String(out_txt));
                let args = te.arguments.as_ref().or_else(|| {
                    te.call_id
                        .as_deref()
                        .and_then(|cid| call_args_by_id.get(cid))
                });
                if let Some(a) = args {
                    row.insert("arguments".to_owned(), Value::Object(a.clone()));
                }
                let is_err = te.is_error.or_else(|| {
                    matches!(
                        te.status,
                        ToolExecutionStatus::Error | ToolExecutionStatus::Rejected
                    )
                    .then_some(true)
                });
                if let Some(err) = is_err {
                    row.insert("is_error".to_owned(), Value::Bool(err));
                }
                row.insert(
                    "timestamp".to_owned(),
                    Value::String(base.timestamp.clone()),
                );
                row.insert("sequence".to_owned(), Value::from(seq_num));
                turn_items.push(row);
            }
            SessionEntry::Checkpoint(chk) => {
                let mut row = Map::new();
                row.insert(
                    "checkpoint_id".to_owned(),
                    Value::String(chk.checkpoint_id.clone()),
                );
                if let Some(diff) = &chk.diff_text {
                    row.insert("diff_text".to_owned(), Value::String(diff.clone()));
                }
                row.insert(
                    "timestamp".to_owned(),
                    Value::String(base.timestamp.clone()),
                );
                row.insert("sequence".to_owned(), Value::from(seq_num));
                checkpoint_diff_blobs.push(row);
            }
            SessionEntry::Custom(cu) if cu.custom_type == TUNNEL_ENVELOPE_CUSTOM_TYPE => {
                let mut row = Map::new();
                row.insert("event_id".to_owned(), Value::String(base.id.clone()));
                row.insert(
                    "event_type".to_owned(),
                    Value::String(TUNNEL_ENVELOPE_CUSTOM_TYPE.to_owned()),
                );
                row.insert(
                    "timestamp".to_owned(),
                    Value::String(base.timestamp.clone()),
                );
                row.insert("sequence".to_owned(), Value::from(seq_num));
                if let Some(CustomData::Tunnel(env)) = &cu.data
                    && let Ok(v) = serde_json::to_value(env)
                {
                    row.insert("payload".to_owned(), v);
                }
                events.push(row);
            }
            other => {
                let mut row = Map::new();
                row.insert("event_id".to_owned(), Value::String(base.id.clone()));
                row.insert(
                    "event_type".to_owned(),
                    Value::String(other.kind().to_owned()),
                );
                row.insert(
                    "timestamp".to_owned(),
                    Value::String(base.timestamp.clone()),
                );
                row.insert("sequence".to_owned(), Value::from(seq_num));
                row.insert("data".to_owned(), json!({ "kind": other.kind() }));
                events.push(row);
            }
        }
    }

    let provider_threads = working
        .session
        .provider_bindings
        .as_ref()
        .map(|list| list.iter().map(binding_to_row).collect())
        .unwrap_or_default();

    let db_schema_version = state
        .db_schema_version
        .as_ref()
        .and_then(|v| serde_json::to_value(v).ok().and_then(|val| val.as_u64()));

    Ok(CodecEncodeOutput {
        native: T3CodeNativeBundle {
            thread_id: working.session.origin.native_session_id.clone(),
            native_path: working.session.origin.native_path.clone(),
            cwd: Some(working.session.workspace.cwd.clone()),
            title: working.session.title.clone(),
            harness_version: working.session.origin.harness_version.clone(),
            db_schema_version,
            project_id: state.project_id.or(working.session.workspace.project_id),
            workspace_git: working.session.workspace.git.clone(),
            fork_run_ids: state.fork_run_ids.unwrap_or_default(),
            runs: state.runs.unwrap_or_default(),
            run_attempts: state.run_attempts.unwrap_or_default(),
            nodes: state.nodes.unwrap_or_default(),
            provider_threads,
            messages,
            plans,
            turn_items,
            checkpoint_diff_blobs,
            command_receipts: state.command_receipts.unwrap_or_default(),
            effect_outbox: state.effect_outbox.unwrap_or_default(),
            projection_metadata: state.projection_metadata.unwrap_or_default(),
            context_handoffs: state.context_handoffs.unwrap_or_default(),
            context_transfers: state.context_transfers.unwrap_or_default(),
            events,
        },
        fidelity_report: report,
    })
}
