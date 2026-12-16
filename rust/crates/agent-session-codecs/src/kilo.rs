//! Sans-I/O Kilo Code (`kilo`) SQLite V1+V2 dual-write codec (`decode_kilo` / `encode_kilo`),
//! deduplicating dual-written V1 (`message`/`part`) and V2 (`event`) records into canonical
//! entries while archiving verbatim V1/V2 rows inside `KiloHarnessState`, decoding `todo` plans
//! & `revert_state`, and embedding `agent-session.envelope.v1` tunnel events cleanly.

use crate::tools::{builtin_native_to_canonical, canonical_tool_to_native};
use crate::types::{CodecDecodeOutput, CodecEncodeOutput, extract_tunneled_session_for};
use agent_session_core::{LowerOptions, lower_session};
use agent_session_schema::{
    ActiveState, AgentSession, AssistantMessageEntry, BuiltinHarness, CANONICAL_SESSION_SCHEMA_ID,
    CanonicalToolName, CheckpointEntry, CheckpointFileChange, CheckpointKind, ContentBlock,
    CustomData, CustomEntry, EntryBase, EntryOrigin, Error, ExecutionStream, ExtensionRegistry,
    FidelityMode, FidelityReport, HarnessName, HarnessStateMap, KiloHarnessState, ModelRef,
    PlanEntry, PlanFormat, ReasoningBlock, ResourceLimits, SPEC_VERSION, SessionEntry,
    SessionMetadata, SessionOrigin, StreamKind, StreamStatus, SystemContextEntry,
    SystemContextMode, SystemEventEntry, TUNNEL_ENVELOPE_CUSTOM_TYPE, TextBlock, TextOrBlocks,
    TokenUsage, ToolCallBlock, ToolResultBlock, ToolSpec, TunnelEnvelope, UserMessageDelivery,
    UserMessageEntry, UserMessageSource, WorkspaceInfo,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// In-memory Kilo Code V1+V2 SQLite bundle decoupled from filesystem/WAL I/O.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct KiloNativeBundle {
    /// Active database channel name (`kilo.db`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub db_channel: Option<String>,
    /// Native Kilo session identifier (`ses_...`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_session_id: Option<String>,
    /// Native SQLite path fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Workspace working directory fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Optional Kilo project record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_record: Option<Map<String, Value>>,
    /// Raw V1 `message` rows.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub v1_messages: Vec<Map<String, Value>>,
    /// Raw V1 `part` rows paired with `v1_messages` via `message_id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub v1_parts: Vec<Map<String, Value>>,
    /// V2 session baseline context epoch row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub v2_context_epoch: Option<Map<String, Value>>,
    /// Raw V2 `event` journal rows (may overlap V1 dual-writes or carry tunnel events).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub v2_events: Vec<Map<String, Value>>,
    /// Kilo `todo` rows projected as [`PlanEntry`] items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub todos: Vec<Map<String, Value>>,
    /// Workspace git snapshot/revert cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revert_state: Option<Value>,
    /// Queued pending inputs captured in `KiloHarnessState`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_inputs: Vec<Map<String, Value>>,
    /// V2 aggregate event sequence cursor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_sequence: Option<Map<String, Value>>,
    /// Legacy source format tag (`kilo-v1`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_source_format: Option<String>,
}

fn parse_kilo_parts(parts: &[&Map<String, Value>]) -> (Vec<ContentBlock>, Option<Value>) {
    let mut blocks = Vec::new();
    let mut snapshot_ref = None;
    for part in parts {
        let data = part.get("data").and_then(Value::as_object).unwrap_or(part);
        let ptype = data.get("type").and_then(Value::as_str).unwrap_or("text");
        match ptype {
            "text" => {
                if let Some(t) = data.get("text").and_then(Value::as_str) {
                    blocks.push(ContentBlock::Text(TextBlock {
                        text: t.to_owned(),
                        synthetic: None,
                        ignored: None,
                    }));
                }
            }
            "reasoning" | "thinking" => {
                blocks.push(ContentBlock::Reasoning(ReasoningBlock {
                    text: data
                        .get("text")
                        .or_else(|| data.get("thinking"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    redacted: None,
                    signature: None,
                    encrypted_content: None,
                    provider_metadata: None,
                    raw_thinking: None,
                }));
            }
            "tool" | "tool_call" => {
                let name = data
                    .get("tool")
                    .or_else(|| data.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("bash")
                    .to_owned();
                let canonical = builtin_native_to_canonical(BuiltinHarness::Kilo, &name)
                    .map(CanonicalToolName::Builtin);
                let call_id = data
                    .get("callID")
                    .or_else(|| data.get("call_id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                blocks.push(ContentBlock::ToolCall(ToolCallBlock {
                    call_id: call_id.clone(),
                    name: name.clone(),
                    canonical_tool: canonical,
                    arguments: data
                        .get("input")
                        .or_else(|| data.get("arguments"))
                        .and_then(Value::as_object)
                        .cloned(),
                    arguments_raw: None,
                    server_name: None,
                    provider_executed: None,
                    provider_metadata: None,
                }));
                if let Some(output) = data.get("output") {
                    let is_err = data.get("is_error").and_then(Value::as_bool);
                    blocks.push(ContentBlock::ToolResult(ToolResultBlock {
                        call_id,
                        tool_name: Some(name),
                        status: Some(if is_err == Some(true) {
                            "error".to_owned()
                        } else {
                            "completed".to_owned()
                        }),
                        is_error: is_err,
                        content: output.as_str().map(|s| TextOrBlocks::Text(s.to_owned())),
                        structured_output: data
                            .get("metadata")
                            .and_then(Value::as_object)
                            .cloned()
                            .and_then(|m| serde_json::from_value(Value::Object(m)).ok()),
                        duration_ms: None,
                    }));
                }
            }
            "snapshot" => {
                snapshot_ref = Some(Value::Object(data.clone()));
            }
            _ => {}
        }
    }
    (blocks, snapshot_ref)
}

/// Decodes a [`KiloNativeBundle`] into a canonical [`AgentSession`].
///
/// Deduplicates dual-written V1 messages and V2 events sharing native message IDs while preserving
/// exact V1 messages/parts and V2 event rows verbatim in [`KiloHarnessState`].
pub fn decode_kilo(
    bundle: &KiloNativeBundle,
    _limits: &ResourceLimits,
) -> Result<CodecDecodeOutput, Error> {
    let fallback_ts = "1970-01-01T00:00:00Z";
    let mut entries = Vec::new();
    let mut prev_id: Option<String> = None;
    let mut latest_model: Option<ModelRef> = None;
    let mut seen_message_ids: BTreeSet<String> = BTreeSet::new();

    if let Some(epoch) = &bundle.v2_context_epoch
        && let Some(baseline) = epoch.get("baseline").and_then(Value::as_str)
    {
        let entry_id = format!("kilo-ent-{}", entries.len());
        let seq = u64::try_from(entries.len()).unwrap_or(u64::MAX);
        let tools_added = epoch.get("tools").and_then(Value::as_array).map(|arr| {
            arr.iter()
                .filter_map(|t| {
                    t.get("name").and_then(Value::as_str).map(|name| ToolSpec {
                        name: name.to_owned(),
                        description: t
                            .get("description")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        parameters: None,
                        input_schema: None,
                        server_name: None,
                    })
                })
                .collect()
        });
        entries.push(SessionEntry::SystemContext(SystemContextEntry {
            base: EntryBase {
                id: entry_id.clone(),
                stream_id: "main".to_owned(),
                seq,
                parent_id: prev_id.clone(),
                logical_parent_id: None,
                timestamp: epoch
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback_ts)
                    .to_owned(),
                completed_at: None,
                origin: EntryOrigin {
                    harness: HarnessName::Builtin(BuiltinHarness::Kilo),
                    native_id: Some("v2_context_epoch".to_owned()),
                    native_type: Some("system_context".to_owned()),
                    native_stream_id: None,
                    native_seq: epoch.get("baseline_seq").and_then(Value::as_i64),
                    raw: Some(Value::Object(epoch.clone())),
                    raw_protobuf_b64: None,
                    extra_fields: None,
                },
                annotations: None,
            },
            mode: SystemContextMode::Full,
            content: Some(baseline.to_owned()),
            sections: None,
            tools_added,
            tools_removed: None,
            deferred_tools: None,
            epoch_seq: epoch.get("baseline_seq").and_then(Value::as_u64),
        }));
        prev_id = Some(entry_id);
    }

    let mut parts_by_msg: BTreeMap<&str, Vec<&Map<String, Value>>> = BTreeMap::new();
    for p in &bundle.v1_parts {
        if let Some(mid) = p.get("message_id").and_then(Value::as_str) {
            parts_by_msg.entry(mid).or_default().push(p);
        }
    }

    for (idx, msg) in bundle.v1_messages.iter().enumerate() {
        let msg_id = msg
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| format!("msg_{idx}"));
        seen_message_ids.insert(msg_id.clone());
        let data = msg.get("data").and_then(Value::as_object).unwrap_or(msg);
        let role = data.get("role").and_then(Value::as_str).unwrap_or("user");
        let ts = msg
            .get("timestamp")
            .or_else(|| data.get("timestamp"))
            .and_then(Value::as_str)
            .unwrap_or(fallback_ts)
            .to_owned();
        let entry_id = format!("kilo-ent-{}", entries.len());
        let seq = u64::try_from(entries.len()).unwrap_or(u64::MAX);

        let attached_parts = parts_by_msg
            .get(msg_id.as_str())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let (mut blocks, snapshot_val) = parse_kilo_parts(attached_parts);
        if blocks.is_empty()
            && let Some(txt) = data
                .get("text")
                .or_else(|| data.get("content"))
                .and_then(Value::as_str)
        {
            blocks.push(ContentBlock::Text(TextBlock {
                text: txt.to_owned(),
                synthetic: None,
                ignored: None,
            }));
        }

        let origin = EntryOrigin {
            harness: HarnessName::Builtin(BuiltinHarness::Kilo),
            native_id: Some(msg_id),
            native_type: Some(role.to_owned()),
            native_stream_id: None,
            native_seq: i64::try_from(idx + 1).ok(),
            raw: Some(Value::Object(msg.clone())),
            raw_protobuf_b64: None,
            extra_fields: None,
        };
        let base = EntryBase {
            id: entry_id.clone(),
            stream_id: "main".to_owned(),
            seq,
            parent_id: prev_id.clone(),
            logical_parent_id: None,
            timestamp: ts,
            completed_at: None,
            origin,
            annotations: None,
        };

        let entry = if role == "assistant" {
            let model = data
                .get("modelID")
                .or_else(|| data.get("model"))
                .and_then(Value::as_str)
                .map(|m| ModelRef {
                    provider: Some(
                        data.get("providerID")
                            .and_then(Value::as_str)
                            .unwrap_or("kilo")
                            .to_owned(),
                    ),
                    model_id: m.to_owned(),
                    variant: data
                        .get("variant")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    display_name: None,
                });
            if model.is_some() {
                latest_model = model.clone();
            }
            let usage = data
                .get("cost")
                .and_then(Value::as_f64)
                .map(|cost| TokenUsage {
                    cost_usd: Some(cost),
                    ..Default::default()
                });
            let snapshot_ref = snapshot_val.and_then(|v| {
                serde_json::from_value(v.clone()).ok().or_else(|| {
                    serde_json::to_string(&v)
                        .ok()
                        .and_then(|s| serde_json::from_value(Value::String(s)).ok())
                })
            });
            SessionEntry::AssistantMessage(AssistantMessageEntry {
                base,
                content: blocks,
                message_id: None,
                model,
                thinking_level: None,
                stop_reason: data
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| Some("stop".to_owned())),
                usage,
                synthetic: None,
                error: None,
                snapshot_ref,
            })
        } else {
            let delivery = match data.get("delivery").and_then(Value::as_str) {
                Some("steer") => Some(UserMessageDelivery::Steer),
                _ => Some(UserMessageDelivery::Immediate),
            };
            let source = match delivery {
                Some(UserMessageDelivery::Steer) => Some(UserMessageSource::Steered),
                _ => Some(UserMessageSource::Human),
            };
            SessionEntry::UserMessage(UserMessageEntry {
                base,
                content: blocks,
                source,
                delivery,
                prompt_id: None,
                xml_envelope: None,
                attachments: None,
            })
        };

        prev_id = Some(entry_id);
        entries.push(entry);
    }

    for todo in &bundle.todos {
        let entry_id = format!("kilo-ent-{}", entries.len());
        let seq = u64::try_from(entries.len()).unwrap_or(u64::MAX);
        let status_str = todo
            .get("status")
            .and_then(Value::as_str)
            .unwrap_or("draft");
        let status = serde_json::from_value(Value::String(status_str.to_owned())).map_err(|e| {
            Error::codec("KILO_TODO_STATUS_ERR", format!("invalid todo status: {e}"))
        })?;
        let format: PlanFormat = serde_json::from_value(Value::String("markdown".to_owned()))
            .map_err(|e| {
                Error::codec("KILO_TODO_FORMAT_ERR", format!("invalid todo format: {e}"))
            })?;
        entries.push(SessionEntry::Plan(PlanEntry {
            base: EntryBase {
                id: entry_id.clone(),
                stream_id: "main".to_owned(),
                seq,
                parent_id: prev_id.clone(),
                logical_parent_id: None,
                timestamp: todo
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback_ts)
                    .to_owned(),
                completed_at: None,
                origin: EntryOrigin {
                    harness: HarnessName::Builtin(BuiltinHarness::Kilo),
                    native_id: Some(
                        todo.get("id")
                            .and_then(Value::as_str)
                            .unwrap_or(&entry_id)
                            .to_owned(),
                    ),
                    native_type: Some("todo".to_owned()),
                    native_stream_id: None,
                    native_seq: None,
                    raw: Some(Value::Object(todo.clone())),
                    raw_protobuf_b64: None,
                    extra_fields: None,
                },
                annotations: None,
            },
            plan_id: todo.get("id").and_then(Value::as_str).map(str::to_owned),
            title: todo.get("title").and_then(Value::as_str).map(str::to_owned),
            status,
            format,
            content: todo
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_owned),
            items: todo
                .get("items")
                .and_then(|v| serde_json::from_value(v.clone()).ok()),
        }));
        prev_id = Some(entry_id);
    }

    for (idx, evt) in bundle.v2_events.iter().enumerate() {
        let etype = evt
            .get("type")
            .or_else(|| evt.get("event_type"))
            .and_then(Value::as_str)
            .unwrap_or("event");
        if let Some(mid) = evt
            .get("message_id")
            .or_else(|| evt.get("native_id"))
            .and_then(Value::as_str)
            && seen_message_ids.contains(mid)
        {
            continue;
        }

        let entry_id = format!("kilo-ent-{}", entries.len());
        let seq = u64::try_from(entries.len()).unwrap_or(u64::MAX);
        let ts = evt
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or(fallback_ts)
            .to_owned();
        let base = EntryBase {
            id: entry_id.clone(),
            stream_id: "main".to_owned(),
            seq,
            parent_id: prev_id.clone(),
            logical_parent_id: None,
            timestamp: ts,
            completed_at: None,
            origin: EntryOrigin {
                harness: HarnessName::Builtin(BuiltinHarness::Kilo),
                native_id: Some(
                    evt.get("id")
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("evt_{idx}")),
                ),
                native_type: Some(etype.to_owned()),
                native_stream_id: None,
                native_seq: evt.get("seq").and_then(Value::as_i64),
                raw: Some(Value::Object(evt.clone())),
                raw_protobuf_b64: None,
                extra_fields: None,
            },
            annotations: None,
        };

        let entry = if etype == TUNNEL_ENVELOPE_CUSTOM_TYPE {
            let data = evt
                .get("data")
                .or_else(|| evt.get("payload"))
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
        } else if etype == "snapshot" {
            let files = evt
                .get("files")
                .and_then(|v| serde_json::from_value::<Vec<CheckpointFileChange>>(v.clone()).ok());
            SessionEntry::Checkpoint(CheckpointEntry {
                base,
                checkpoint_id: evt
                    .get("checkpoint_id")
                    .or_else(|| evt.get("ref"))
                    .and_then(Value::as_str)
                    .unwrap_or(&entry_id)
                    .to_owned(),
                scope_id: None,
                parent_checkpoint_id: None,
                checkpoint_kind: CheckpointKind::GitSnapshot,
                git_ref: evt.get("ref").and_then(Value::as_str).map(str::to_owned),
                from_seq: None,
                to_seq: None,
                workspace_restore_status: evt
                    .get("workspace_restore_status")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                diff_text: None,
                files,
            })
        } else {
            SessionEntry::SystemEvent(SystemEventEntry {
                base,
                subtype: etype.to_owned(),
                level: Some("info".to_owned()),
                message: evt
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                duration_ms: None,
                error: None,
                data: Some(evt.clone()),
            })
        };
        prev_id = Some(entry_id);
        entries.push(entry);
    }

    let kilo_state = KiloHarnessState {
        db_channel: bundle.db_channel.clone(),
        project_record: bundle.project_record.clone(),
        v1_raw_messages: if bundle.v1_messages.is_empty() {
            None
        } else {
            Some(bundle.v1_messages.clone())
        },
        v1_raw_parts: if bundle.v1_parts.is_empty() {
            None
        } else {
            Some(bundle.v1_parts.clone())
        },
        v2_context_epoch: bundle.v2_context_epoch.clone(),
        pending_inputs: if bundle.pending_inputs.is_empty() {
            None
        } else {
            Some(bundle.pending_inputs.clone())
        },
        event_sequence: bundle
            .event_sequence
            .as_ref()
            .and_then(|m| serde_json::from_value(Value::Object(m.clone())).ok()),
        raw_events: if bundle.v2_events.is_empty() {
            None
        } else {
            Some(bundle.v2_events.clone())
        },
        legacy_source_format: bundle.legacy_source_format.clone(),
    };

    let revert_state = bundle
        .revert_state
        .as_ref()
        .and_then(|v| serde_json::from_value(v.clone()).ok());

    let native_id = bundle
        .native_session_id
        .clone()
        .unwrap_or_else(|| "kilo-unknown".to_owned());
    let cwd = bundle.cwd.clone().unwrap_or_else(|| "/".to_owned());
    let created_at = entries
        .first()
        .map_or_else(|| fallback_ts.to_owned(), |e| e.base().timestamp.clone());
    let updated_at = entries.last().map(|e| e.base().timestamp.clone());

    let kilo_harness = HarnessName::Builtin(BuiltinHarness::Kilo);
    let session = AgentSession {
        schema_uri: Some(CANONICAL_SESSION_SCHEMA_ID.to_owned()),
        spec_version: SPEC_VERSION.to_owned(),
        extensions: None,
        session: SessionMetadata {
            id: format!("as-kilo-{native_id}"),
            title: None,
            slug: None,
            created_at,
            updated_at,
            archived_at: None,
            workspace: WorkspaceInfo {
                cwd: cwd.clone(),
                roots: Some(vec![cwd]),
                project_id: bundle
                    .project_record
                    .as_ref()
                    .and_then(|p| p.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                git: None,
                sandboxes: None,
            },
            origin: SessionOrigin {
                harness: kilo_harness.clone(),
                harness_version: None,
                schema_version: Some("kilo-sqlite-v1+v2".to_owned()),
                surface: Some("cli".to_owned()),
                native_session_id: Some(native_id),
                native_path: bundle.native_path.clone(),
                parent_session_ref: None,
                raw_metadata: None,
            },
            active_state: Some(ActiveState {
                active_stream_id: Some("main".to_owned()),
                active_leaf_id: prev_id.clone(),
                model: latest_model.clone(),
                revert_state,
                ..Default::default()
            }),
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
            status: Some(StreamStatus::Idle),
            wait_kind: None,
            active_leaf_id: prev_id,
            model: latest_model,
            fork_lineage: None,
            raw_metadata: None,
        }],
        entries,
        artifacts: None,
        harness_state: Some(HarnessStateMap {
            kilo: Some(kilo_state),
            ..Default::default()
        }),
        fidelity_report: Some(FidelityReport {
            source_harness: Some(kilo_harness),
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

/// Encodes a canonical [`AgentSession`] into a [`KiloNativeBundle`], unwrapping tunneled
/// payloads, preserving verbatim V1+V2 rows for same-harness sessions, and emitting V2 events
/// (including `agent-session.envelope.v1` tunnel frames) for foreign sessions.
pub fn encode_kilo(
    session: &AgentSession,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<KiloNativeBundle>, Error> {
    let kilo_harness = HarnessName::Builtin(BuiltinHarness::Kilo);
    let (working, mut report) =
        if let Some(recovered) = extract_tunneled_session_for(session, &kilo_harness, limits)? {
            let rep = FidelityReport {
                source_harness: Some(kilo_harness.clone()),
                target_harness: Some(kilo_harness.clone()),
                lossless: true,
                mode: Some(FidelityMode::Tunneled),
                degradations: Vec::new(),
            };
            (recovered, rep)
        } else {
            let mut opts = options.clone();
            opts.target_harness = kilo_harness.clone();
            lower_session(session, &opts, registry)?
        };
    report.target_harness = Some(kilo_harness.clone());

    let state = working
        .harness_state
        .as_ref()
        .and_then(|hs| hs.kilo.clone())
        .unwrap_or_default();

    let all_kilo = working.session.origin.harness == kilo_harness
        && working
            .entries
            .iter()
            .all(|e| e.base().origin.harness == kilo_harness);

    let (v1_messages, v1_parts, v2_events, todos) = if all_kilo {
        let mut t_rows = Vec::new();
        for e in &working.entries {
            if e.base().origin.native_type.as_deref() == Some("todo")
                && let Some(Value::Object(raw_obj)) = &e.base().origin.raw
            {
                t_rows.push(raw_obj.clone());
            }
        }
        (
            state.v1_raw_messages.unwrap_or_default(),
            state.v1_raw_parts.unwrap_or_default(),
            state.raw_events.unwrap_or_default(),
            t_rows,
        )
    } else {
        let mut v1_msgs = state.v1_raw_messages.unwrap_or_default();
        let mut v1_pts = state.v1_raw_parts.unwrap_or_default();
        let mut v2_evts = Vec::new();
        let mut t_rows = Vec::new();

        let mut exec_by_call_id: BTreeMap<String, (String, Option<bool>)> = BTreeMap::new();
        for entry in &working.entries {
            match entry {
                SessionEntry::ToolExecution(te) => {
                    if let Some(cid) = &te.call_id {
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
                        let is_err = te.is_error.or_else(|| {
                            matches!(
                                te.status,
                                agent_session_schema::ToolExecutionStatus::Error
                                    | agent_session_schema::ToolExecutionStatus::Rejected
                            )
                            .then_some(true)
                        });
                        exec_by_call_id.insert(cid.clone(), (out_txt, is_err));
                    }
                }
                SessionEntry::UserMessage(u) => {
                    for block in &u.content {
                        if let ContentBlock::ToolResult(tr) = block
                            && let Some(cid) = &tr.call_id
                        {
                            let out_txt = tr
                                .content
                                .as_ref()
                                .map(|tb| match tb {
                                    TextOrBlocks::Text(s) => s.clone(),
                                    TextOrBlocks::Blocks(blocks) => blocks
                                        .iter()
                                        .filter_map(|b| match b {
                                            ContentBlock::Text(t) => Some(t.text.as_str()),
                                            _ => None,
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                })
                                .unwrap_or_default();
                            exec_by_call_id
                                .entry(cid.clone())
                                .or_insert((out_txt, tr.is_error));
                        }
                    }
                }
                _ => {}
            }
        }

        for (idx, entry) in working.entries.iter().enumerate() {
            let base = entry.base();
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
                    row.insert(
                        "timestamp".to_owned(),
                        Value::String(base.timestamp.clone()),
                    );
                    row.insert("data".to_owned(), json!({ "role": "user", "text": text }));
                    v1_msgs.push(row);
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
                    row.insert(
                        "timestamp".to_owned(),
                        Value::String(base.timestamp.clone()),
                    );
                    row.insert(
                        "data".to_owned(),
                        json!({ "role": "assistant", "text": text }),
                    );
                    v1_msgs.push(row);

                    let tool_calls: Vec<&ToolCallBlock> = a
                        .content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::ToolCall(tc) => Some(tc),
                            _ => None,
                        })
                        .collect();
                    if !tool_calls.is_empty() {
                        if !text.is_empty() {
                            v1_pts.push(
                                json!({
                                    "id": format!("{}-txt", base.id),
                                    "message_id": base.id,
                                    "data": { "type": "text", "text": text }
                                })
                                .as_object()
                                .cloned()
                                .unwrap_or_default(),
                            );
                        }
                        for (tc_idx, tc) in tool_calls.into_iter().enumerate() {
                            let native_name = tc
                                .canonical_tool
                                .as_ref()
                                .and_then(|c| canonical_tool_to_native(&kilo_harness, c, None))
                                .unwrap_or_else(|| tc.name.clone());
                            let mut part_data = Map::new();
                            part_data.insert("type".to_owned(), Value::String("tool".to_owned()));
                            part_data.insert("tool".to_owned(), Value::String(native_name));
                            if let Some(cid) = &tc.call_id {
                                part_data.insert("callID".to_owned(), Value::String(cid.clone()));
                                if let Some((out_txt, is_err)) = exec_by_call_id.get(cid) {
                                    part_data.insert(
                                        "output".to_owned(),
                                        Value::String(out_txt.clone()),
                                    );
                                    if let Some(err) = is_err {
                                        part_data.insert("is_error".to_owned(), Value::Bool(*err));
                                    }
                                }
                            }
                            if let Some(args) = &tc.arguments {
                                part_data.insert("input".to_owned(), Value::Object(args.clone()));
                            }
                            let mut pt = Map::new();
                            pt.insert(
                                "id".to_owned(),
                                Value::String(format!("{}-tc-{tc_idx}", base.id)),
                            );
                            pt.insert("message_id".to_owned(), Value::String(base.id.clone()));
                            pt.insert("data".to_owned(), Value::Object(part_data));
                            v1_pts.push(pt);
                        }
                    }
                }
                SessionEntry::Plan(p) => {
                    let mut row = Map::new();
                    row.insert(
                        "id".to_owned(),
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
                    t_rows.push(row);
                }
                SessionEntry::ToolExecution(te) => {
                    let native_name = te
                        .canonical_tool
                        .as_ref()
                        .and_then(|c| canonical_tool_to_native(&kilo_harness, c, None))
                        .unwrap_or_else(|| te.tool_name.clone());
                    let mut evt = Map::new();
                    evt.insert("id".to_owned(), Value::String(base.id.clone()));
                    evt.insert("seq".to_owned(), Value::from(idx + 1));
                    evt.insert(
                        "type".to_owned(),
                        Value::String("tool_execution".to_owned()),
                    );
                    evt.insert("tool".to_owned(), Value::String(native_name));
                    if let Some(cid) = &te.call_id {
                        evt.insert("call_id".to_owned(), Value::String(cid.clone()));
                    }
                    let is_err = te.is_error.or_else(|| {
                        matches!(
                            te.status,
                            agent_session_schema::ToolExecutionStatus::Error
                                | agent_session_schema::ToolExecutionStatus::Rejected
                        )
                        .then_some(true)
                    });
                    if let Some(err) = is_err {
                        evt.insert("is_error".to_owned(), Value::Bool(err));
                    }
                    if let Some(args) = &te.arguments {
                        evt.insert("arguments".to_owned(), Value::Object(args.clone()));
                    }
                    evt.insert(
                        "timestamp".to_owned(),
                        Value::String(base.timestamp.clone()),
                    );
                    v2_evts.push(evt);
                }
                SessionEntry::Custom(cu) if cu.custom_type == TUNNEL_ENVELOPE_CUSTOM_TYPE => {
                    let mut evt = Map::new();
                    evt.insert("id".to_owned(), Value::String(base.id.clone()));
                    evt.insert("seq".to_owned(), Value::from(idx + 1));
                    evt.insert(
                        "type".to_owned(),
                        Value::String(TUNNEL_ENVELOPE_CUSTOM_TYPE.to_owned()),
                    );
                    evt.insert(
                        "timestamp".to_owned(),
                        Value::String(base.timestamp.clone()),
                    );
                    if let Some(CustomData::Tunnel(env)) = &cu.data
                        && let Ok(v) = serde_json::to_value(env)
                    {
                        evt.insert("data".to_owned(), v);
                    }
                    v2_evts.push(evt);
                }
                other => {
                    let mut evt = Map::new();
                    evt.insert("id".to_owned(), Value::String(base.id.clone()));
                    evt.insert("seq".to_owned(), Value::from(idx + 1));
                    evt.insert("type".to_owned(), Value::String(other.kind().to_owned()));
                    evt.insert(
                        "timestamp".to_owned(),
                        Value::String(base.timestamp.clone()),
                    );
                    v2_evts.push(evt);
                }
            }
        }
        (v1_msgs, v1_pts, v2_evts, t_rows)
    };

    Ok(CodecEncodeOutput {
        native: KiloNativeBundle {
            db_channel: state.db_channel,
            native_session_id: working.session.origin.native_session_id,
            native_path: working.session.origin.native_path,
            cwd: Some(working.session.workspace.cwd),
            project_record: state.project_record,
            v1_messages,
            v1_parts,
            v2_context_epoch: state.v2_context_epoch,
            v2_events,
            todos,
            revert_state: working
                .session
                .active_state
                .and_then(|s| s.revert_state)
                .and_then(|r| serde_json::to_value(r).ok()),
            pending_inputs: state.pending_inputs.unwrap_or_default(),
            event_sequence: state.event_sequence.and_then(|s| {
                serde_json::to_value(s)
                    .ok()
                    .and_then(|v| v.as_object().cloned())
            }),
            legacy_source_format: state.legacy_source_format,
        },
        fidelity_report: report,
    })
}
