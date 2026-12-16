//! Sans-I/O Strix (`strix`) SQLite + coordinator snapshot codec (`decode_strix` / `encode_strix`),
//! rebuilding multi-agent hierarchies from `coordinator_snapshot.parent_of`, computing
//! destructive-compaction epoch fingerprints `(native_row_count, native_first_row_id,
//! native_first_row_hash)`, preserving `approval_history`, elided media placeholders, and
//! `vulnerabilities.json` external artifacts.

use crate::tools::{builtin_native_to_canonical, canonical_tool_to_native};
use crate::types::{CodecDecodeOutput, CodecEncodeOutput, extract_tunneled_session_for};
use agent_session_core::{LowerOptions, lower_session};
use agent_session_schema::{
    ActiveState, AgentSession, ArtifactContent, ArtifactEncoding, AssistantMessageEntry,
    BuiltinCanonicalTool, BuiltinHarness, CANONICAL_SESSION_SCHEMA_ID, CanonicalToolName,
    CompactionEntry, CompactionTrigger, ContentBlock, CustomData, CustomEntry, EntryBase,
    EntryOrigin, Error, ExecutionStream, ExtensionRegistry, ExternalArtifact, FidelityMode,
    FidelityReport, HarnessName, HarnessStateMap, MediaBlock, NativeRowId, PermissionEventEntry,
    PermissionScope, ResourceLimits, SPEC_VERSION, SessionEntry, SessionMetadata, SessionOrigin,
    StreamKind, StreamStatus, StrixCoordinatorSnapshot, StrixHarnessState, SyncCursor,
    TUNNEL_ENVELOPE_CUSTOM_TYPE, TextBlock, ToolCallBlock, ToolExecutionEntry, ToolExecutionStatus,
    TunnelEnvelope, UserMessageDelivery, UserMessageEntry, UserMessageSource, WorkspaceInfo,
    sha256_canonical_json,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};

/// Native Strix `agent_messages` table row representation decoupled from SQLite I/O.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StrixMessageRow {
    /// SQLite row primary key (`INTEGER PRIMARY KEY`).
    pub id: i64,
    /// Strix coordinator agent identifier (`agent-root`, `agent-ssrf-01`, etc.).
    pub agent_id: String,
    /// Agent-local sequence number.
    pub seq: u64,
    /// Native message role (`user`, `assistant`, `system`, `tool`, `custom`).
    pub role: String,
    /// Structured JSON content (`string` or block list / function call payload).
    pub content: Value,
    /// RFC 3339 row timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// Optional native subtype (`message:user`, `create_agent`, `function_call`, `function_call_output`, `conversation_checkpoint`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_type: Option<String>,
    /// Verbatim raw row object if captured alongside structured fields.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw: Option<Map<String, Value>>,
}

/// Complete in-memory Strix run bundle (`agents.db`, `.state/agents.json`, `approval-history`,
/// and `vulnerabilities.json`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct StrixNativeBundle {
    /// Strix run identifier (`pentest-20261210`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_name: Option<String>,
    /// Native DB directory or `.sqlite` file path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Workspace working directory fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Operator prompt string starting the run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_instruction: Option<String>,
    /// Targets metadata passed to Strix (`targets_info`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub targets_info: Vec<Map<String, Value>>,
    /// Coordinator multi-agent snapshot (`.state/agents.json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coordinator_snapshot: Option<StrixCoordinatorSnapshot>,
    /// Ordered `agent_messages` rows across all agents in the run.
    #[serde(default)]
    pub agent_messages: Vec<StrixMessageRow>,
    /// Approval history records (`approval-history/<hash>.jsonl`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub approval_history: Vec<Map<String, Value>>,
    /// SHA/hash naming the approval history file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval_history_path_hash: Option<String>,
    /// Optional `vulnerabilities.json` report content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vulnerabilities_json: Option<Value>,
    /// Prior observed destructive compaction counter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destructive_compaction_count: Option<u64>,
}

/// Computes Strix destructive-compaction fingerprint `(native_row_count, native_first_row_id, native_first_row_hash)`.
pub fn compute_strix_fingerprint(
    rows: &[StrixMessageRow],
) -> Result<(u64, Option<NativeRowId>, Option<String>), Error> {
    let count = u64::try_from(rows.len()).unwrap_or(u64::MAX);
    let Some(first) = rows.first() else {
        return Ok((0, None, None));
    };
    let val = serde_json::to_value(first).map_err(|e| {
        Error::codec(
            "STRIX_FINGERPRINT_ERROR",
            format!("failed serializing first Strix row for digest: {e}"),
        )
    })?;
    let hash = sha256_canonical_json(&val)?;
    Ok((count, Some(NativeRowId::Integer(first.id)), Some(hash)))
}

fn compute_agent_depth(
    agent_id: &str,
    parent_of: Option<&BTreeMap<String, Option<String>>>,
) -> u64 {
    let Some(parents) = parent_of else {
        return 0;
    };
    let mut depth = 0u64;
    let mut cursor = agent_id;
    let mut visited = BTreeSet::new();
    while visited.insert(cursor.to_owned()) {
        let Some(Some(parent)) = parents.get(cursor) else {
            break;
        };
        depth += 1;
        cursor = parent.as_str();
    }
    depth
}

fn parse_strix_blocks(content: &Value, is_tool_output: bool) -> Vec<ContentBlock> {
    if let Some(s) = content.as_str() {
        return vec![ContentBlock::Text(TextBlock {
            text: s.to_owned(),
            synthetic: None,
            ignored: None,
        })];
    }
    if let Some(arr) = content.as_array() {
        let mut out = Vec::new();
        for item in arr {
            let btype = item.get("type").and_then(Value::as_str).unwrap_or("text");
            match btype {
                "media" => {
                    if let Ok(m) = serde_json::from_value::<MediaBlock>(item.clone()) {
                        out.push(ContentBlock::Media(m));
                    }
                }
                "tool_call" | "function_call" => {
                    let name = item
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("shell")
                        .to_owned();
                    let canonical = builtin_native_to_canonical(BuiltinHarness::Strix, &name)
                        .map(CanonicalToolName::Builtin);
                    out.push(ContentBlock::ToolCall(ToolCallBlock {
                        call_id: item
                            .get("call_id")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        name,
                        canonical_tool: canonical,
                        arguments: item.get("arguments").and_then(Value::as_object).cloned(),
                        arguments_raw: None,
                        server_name: None,
                        provider_executed: None,
                        provider_metadata: None,
                    }));
                }
                _ => {
                    if let Some(txt) = item.get("text").and_then(Value::as_str) {
                        out.push(ContentBlock::Text(TextBlock {
                            text: txt.to_owned(),
                            synthetic: None,
                            ignored: None,
                        }));
                    } else if is_tool_output
                        && item.get("media_type").is_some()
                        && let Ok(m) = serde_json::from_value::<MediaBlock>(item.clone())
                    {
                        out.push(ContentBlock::Media(m));
                    }
                }
            }
        }
        return out;
    }
    if let Some(obj) = content.as_object() {
        if let Some(txt) = obj.get("text").and_then(Value::as_str) {
            return vec![ContentBlock::Text(TextBlock {
                text: txt.to_owned(),
                synthetic: None,
                ignored: None,
            })];
        }
        if is_tool_output
            && obj.get("encoding").and_then(Value::as_str) == Some("elided")
            && let Ok(m) = serde_json::from_value::<MediaBlock>(content.clone())
        {
            return vec![ContentBlock::Media(m)];
        }
    }
    Vec::new()
}

/// Decodes a [`StrixNativeBundle`] into a canonical [`AgentSession`].
pub fn decode_strix(
    bundle: &StrixNativeBundle,
    _limits: &ResourceLimits,
) -> Result<CodecDecodeOutput, Error> {
    let fallback_ts = "1970-01-01T00:00:00Z";
    let (row_count, first_row_id, first_row_hash) =
        compute_strix_fingerprint(&bundle.agent_messages)?;

    let mut entries =
        Vec::with_capacity(bundle.agent_messages.len() + bundle.approval_history.len());
    let mut prev_by_stream: BTreeMap<String, String> = BTreeMap::new();
    let mut compaction_count = 0u64;
    let mut root_agent_id: Option<String> = None;

    if let Some(snap) = &bundle.coordinator_snapshot
        && let Some(parents) = &snap.parent_of
    {
        root_agent_id = parents
            .iter()
            .find_map(|(k, v)| v.is_none().then(|| k.clone()));
    }

    for (idx, row) in bundle.agent_messages.iter().enumerate() {
        if root_agent_id.is_none() {
            root_agent_id = Some(row.agent_id.clone());
        }
        let stream_id = row.agent_id.clone();
        let parent_id = prev_by_stream.get(&stream_id).cloned();
        let entry_id = format!("strix-ent-{idx}");
        let ts = row
            .timestamp
            .clone()
            .unwrap_or_else(|| fallback_ts.to_owned());

        let raw_val = row
            .raw
            .as_ref()
            .map(|r| Value::Object(r.clone()))
            .or_else(|| serde_json::to_value(row).ok());
        let native_type = row
            .native_type
            .clone()
            .unwrap_or_else(|| format!("message:{}", row.role));

        let origin = EntryOrigin {
            harness: HarnessName::Builtin(BuiltinHarness::Strix),
            native_id: Some(row.id.to_string()),
            native_type: Some(native_type.clone()),
            native_stream_id: Some(row.agent_id.clone()),
            native_seq: i64::try_from(row.seq).ok(),
            raw: raw_val,
            raw_protobuf_b64: None,
            extra_fields: None,
        };

        let base = EntryBase {
            id: entry_id.clone(),
            stream_id: stream_id.clone(),
            seq: u64::try_from(entries.len()).unwrap_or(u64::MAX),
            parent_id,
            logical_parent_id: None,
            timestamp: ts,
            completed_at: None,
            origin,
            annotations: None,
        };

        let raw_text_opt = row.content.as_str().map(str::to_owned);
        let is_checkpoint = native_type == "conversation_checkpoint"
            || raw_text_opt
                .as_deref()
                .is_some_and(|t| t.contains("<conversation-checkpoint>"));

        let entry = if is_checkpoint {
            compaction_count += 1;
            let summary = raw_text_opt
                .or_else(|| {
                    row.raw
                        .as_ref()
                        .and_then(|r| r.get("summary"))
                        .and_then(Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "<conversation-checkpoint>".to_owned());
            SessionEntry::Compaction(CompactionEntry {
                base,
                trigger: CompactionTrigger::DestructiveRewrite,
                summary,
                recent: None,
                first_kept_entry_id: None,
                replacement_entries: None,
                pre_tokens: row
                    .raw
                    .as_ref()
                    .and_then(|r| r.get("pre_tokens"))
                    .and_then(Value::as_u64),
                post_tokens: row
                    .raw
                    .as_ref()
                    .and_then(|r| r.get("post_tokens"))
                    .and_then(Value::as_u64),
                window_id: None,
                window_number: None,
                system_checkpoint: None,
                usage: None,
                details: None,
                from_extension: None,
            })
        } else if native_type == TUNNEL_ENVELOPE_CUSTOM_TYPE {
            let data = serde_json::from_value::<TunnelEnvelope>(row.content.clone())
                .ok()
                .map(|env| CustomData::Tunnel(Box::new(env)))
                .or_else(|| Some(CustomData::Json(row.content.clone())));
            SessionEntry::Custom(CustomEntry {
                base,
                custom_type: TUNNEL_ENVELOPE_CUSTOM_TYPE.to_owned(),
                participates_in_context: false,
                display: Some(false),
                content: None,
                data,
            })
        } else if native_type == "function_call_output" || row.role == "tool" {
            let tool_name = row
                .raw
                .as_ref()
                .and_then(|r| r.get("tool_name"))
                .and_then(Value::as_str)
                .unwrap_or("agent_browser")
                .to_owned();
            let canonical_tool = builtin_native_to_canonical(BuiltinHarness::Strix, &tool_name)
                .map(CanonicalToolName::Builtin)
                .or(Some(CanonicalToolName::Builtin(
                    BuiltinCanonicalTool::Custom,
                )));
            let is_err = row
                .raw
                .as_ref()
                .and_then(|r| r.get("is_error"))
                .and_then(Value::as_bool);
            let blocks = parse_strix_blocks(&row.content, true);
            SessionEntry::ToolExecution(ToolExecutionEntry {
                base,
                call_id: row
                    .raw
                    .as_ref()
                    .and_then(|r| r.get("call_id"))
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
                arguments: None,
                arguments_raw: None,
                is_error: is_err,
                content: Some(blocks),
                structured_output: None,
                duration_ms: None,
                server_name: None,
            })
        } else if native_type == "function_call" || native_type == "create_agent" {
            let tool_name = row
                .raw
                .as_ref()
                .and_then(|r| r.get("tool_name").or_else(|| r.get("name")))
                .and_then(Value::as_str)
                .unwrap_or_else(|| {
                    if native_type == "create_agent" {
                        "create_agent"
                    } else {
                        "shell"
                    }
                })
                .to_owned();
            let canonical_tool = builtin_native_to_canonical(BuiltinHarness::Strix, &tool_name)
                .map(CanonicalToolName::Builtin);
            let call_id = row
                .raw
                .as_ref()
                .and_then(|r| r.get("call_id"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let args = row.content.as_object().cloned().or_else(|| {
                row.raw
                    .as_ref()
                    .and_then(|r| r.get("arguments"))
                    .and_then(Value::as_object)
                    .cloned()
            });
            SessionEntry::AssistantMessage(AssistantMessageEntry {
                base,
                content: vec![ContentBlock::ToolCall(ToolCallBlock {
                    call_id,
                    name: tool_name,
                    canonical_tool,
                    arguments: args,
                    arguments_raw: None,
                    server_name: None,
                    provider_executed: None,
                    provider_metadata: None,
                })],
                message_id: None,
                model: None,
                thinking_level: None,
                stop_reason: Some("tool_calls".to_owned()),
                usage: None,
                synthetic: None,
                error: None,
                snapshot_ref: None,
            })
        } else if row.role == "user" {
            SessionEntry::UserMessage(UserMessageEntry {
                base,
                content: parse_strix_blocks(&row.content, false),
                source: Some(UserMessageSource::Human),
                delivery: Some(UserMessageDelivery::Immediate),
                prompt_id: None,
                xml_envelope: None,
                attachments: None,
            })
        } else {
            SessionEntry::AssistantMessage(AssistantMessageEntry {
                base,
                content: parse_strix_blocks(&row.content, false),
                message_id: None,
                model: None,
                thinking_level: None,
                stop_reason: Some("stop".to_owned()),
                usage: None,
                synthetic: None,
                error: None,
                snapshot_ref: None,
            })
        };

        prev_by_stream.insert(stream_id, entry_id);
        entries.push(entry);
    }

    for (idx, appr) in bundle.approval_history.iter().enumerate() {
        let stream_id = appr
            .get("stream_id")
            .or_else(|| appr.get("agent_id"))
            .and_then(Value::as_str)
            .or(root_agent_id.as_deref())
            .unwrap_or("agent-root")
            .to_owned();
        let entry_id = format!("strix-appr-{idx}");
        let seq = u64::try_from(entries.len()).unwrap_or(u64::MAX);
        entries.push(SessionEntry::PermissionEvent(PermissionEventEntry {
            base: EntryBase {
                id: entry_id.clone(),
                stream_id: stream_id.clone(),
                seq,
                parent_id: prev_by_stream.get(&stream_id).cloned(),
                logical_parent_id: None,
                timestamp: appr
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .unwrap_or(fallback_ts)
                    .to_owned(),
                completed_at: None,
                origin: EntryOrigin {
                    harness: HarnessName::Builtin(BuiltinHarness::Strix),
                    native_id: Some(
                        appr.get("id")
                            .and_then(Value::as_str)
                            .unwrap_or(&entry_id)
                            .to_owned(),
                    ),
                    native_type: Some("approval_history".to_owned()),
                    native_stream_id: Some(stream_id.clone()),
                    native_seq: None,
                    raw: Some(Value::Object(appr.clone())),
                    raw_protobuf_b64: None,
                    extra_fields: None,
                },
                annotations: None,
            },
            action: appr
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("shell")
                .to_owned(),
            target: appr
                .get("target")
                .and_then(Value::as_str)
                .map(str::to_owned),
            is_directory: None,
            allow: Some(appr.get("allow").and_then(Value::as_bool).unwrap_or(true)),
            scope: Some(match appr.get("scope").and_then(Value::as_str) {
                Some("conversation") | Some("session") => PermissionScope::Conversation,
                Some("workspace") => PermissionScope::Workspace,
                Some("global") => PermissionScope::Global,
                _ => PermissionScope::Once,
            }),
            user_deny_instruction: None,
            summary: appr
                .get("summary")
                .and_then(Value::as_str)
                .map(str::to_owned),
            content: appr
                .get("content")
                .and_then(Value::as_str)
                .map(str::to_owned),
            rule_source: Some("interactive_user".to_owned()),
        }));
        prev_by_stream.insert(stream_id, entry_id);
    }

    let mut streams = Vec::new();
    if let Some(snap) = &bundle.coordinator_snapshot {
        let mut agent_ids: BTreeSet<String> = BTreeSet::new();
        if let Some(parents) = &snap.parent_of {
            agent_ids.extend(parents.keys().cloned());
        }
        if let Some(statuses) = &snap.statuses {
            agent_ids.extend(statuses.keys().cloned());
        }
        agent_ids.extend(prev_by_stream.keys().cloned());
        for aid in agent_ids {
            let parent = snap
                .parent_of
                .as_ref()
                .and_then(|parents| parents.get(&aid))
                .cloned()
                .flatten();
            let depth = compute_agent_depth(&aid, snap.parent_of.as_ref());
            let kind = if parent.is_none() && depth == 0 {
                StreamKind::Main
            } else {
                StreamKind::Subagent
            };
            let status = snap
                .statuses
                .as_ref()
                .and_then(|s| s.get(&aid))
                .and_then(|s| {
                    serde_json::from_value::<StreamStatus>(Value::String(s.clone())).ok()
                });
            streams.push(ExecutionStream {
                id: aid.clone(),
                kind,
                parent_stream_id: parent,
                spawned_by_entry_id: None,
                spawned_by_tool_call_id: None,
                depth: Some(depth),
                name: snap.names.as_ref().and_then(|m| m.get(&aid)).cloned(),
                role: snap
                    .metadata
                    .as_ref()
                    .and_then(|m| m.get(&aid))
                    .and_then(|obj| obj.get("role"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                nickname: None,
                agent_path: None,
                status,
                wait_kind: snap
                    .wait_kinds
                    .as_ref()
                    .and_then(|m| m.get(&aid))
                    .and_then(|s| serde_json::from_value(Value::String(s.clone())).ok()),
                active_leaf_id: prev_by_stream.get(&aid).cloned(),
                model: None,
                fork_lineage: None,
                raw_metadata: snap.metadata.as_ref().and_then(|m| m.get(&aid)).cloned(),
            });
        }
    } else {
        let root_id = root_agent_id
            .clone()
            .unwrap_or_else(|| "agent-root".to_owned());
        streams.push(ExecutionStream {
            id: root_id.clone(),
            kind: StreamKind::Main,
            parent_stream_id: None,
            spawned_by_entry_id: None,
            spawned_by_tool_call_id: None,
            depth: Some(0),
            name: None,
            role: Some("coordinator".to_owned()),
            nickname: None,
            agent_path: None,
            status: Some(StreamStatus::Idle),
            wait_kind: None,
            active_leaf_id: prev_by_stream.get(&root_id).cloned(),
            model: None,
            fork_lineage: None,
            raw_metadata: None,
        });
    }

    let artifacts = match &bundle.vulnerabilities_json {
        Some(v) => {
            let content: ArtifactContent = serde_json::from_value(v.clone()).map_err(|e| {
                Error::codec(
                    "STRIX_ARTIFACT_CONTENT_ERR",
                    format!("invalid vulnerabilities.json content: {e}"),
                )
            })?;
            Some(vec![ExternalArtifact {
                id: "strix-vulns".to_owned(),
                kind: "vulnerability_report".to_owned(),
                relative_path: "vulnerabilities.json".to_owned(),
                mime_type: Some("application/json".to_owned()),
                encoding: ArtifactEncoding::Json,
                content,
                sha256: None,
                metadata: None,
            }])
        }
        None => None,
    };

    let strix_harness = HarnessName::Builtin(BuiltinHarness::Strix);
    let total_compactions = bundle
        .destructive_compaction_count
        .map_or(compaction_count, |prev| prev.max(compaction_count));
    let mut sync_cursors = BTreeMap::new();
    sync_cursors.insert(
        strix_harness.clone(),
        SyncCursor {
            native_row_count: Some(row_count),
            native_first_row_id: first_row_id,
            native_first_row_hash: first_row_hash,
            compaction_epoch: Some(total_compactions),
            ..Default::default()
        },
    );

    let run_name = bundle
        .run_name
        .clone()
        .unwrap_or_else(|| "strix-run".to_owned());
    let cwd = bundle.cwd.clone().unwrap_or_else(|| "/".to_owned());
    let created_at = entries
        .first()
        .map_or_else(|| fallback_ts.to_owned(), |e| e.base().timestamp.clone());
    let updated_at = entries.last().map(|e| e.base().timestamp.clone());
    let active_stream = root_agent_id.or_else(|| streams.first().map(|s| s.id.clone()));

    let strix_state = StrixHarnessState {
        run_name: bundle.run_name.clone(),
        targets_info: if bundle.targets_info.is_empty() {
            None
        } else {
            Some(bundle.targets_info.clone())
        },
        user_instruction: bundle.user_instruction.clone(),
        coordinator_snapshot: bundle.coordinator_snapshot.clone(),
        approval_history_path_hash: bundle.approval_history_path_hash.clone(),
        destructive_compaction_count: Some(total_compactions),
    };

    let session = AgentSession {
        schema_uri: Some(CANONICAL_SESSION_SCHEMA_ID.to_owned()),
        spec_version: SPEC_VERSION.to_owned(),
        extensions: None,
        session: SessionMetadata {
            id: format!("as-strix-{run_name}"),
            title: bundle.run_name.clone(),
            slug: None,
            created_at,
            updated_at,
            archived_at: None,
            workspace: WorkspaceInfo {
                cwd: cwd.clone(),
                roots: Some(vec![cwd]),
                project_id: None,
                git: None,
                sandboxes: None,
            },
            origin: SessionOrigin {
                harness: strix_harness.clone(),
                harness_version: None,
                schema_version: Some("agents-db-v1".to_owned()),
                surface: Some("cli".to_owned()),
                native_session_id: Some(run_name),
                native_path: bundle.native_path.clone(),
                parent_session_ref: None,
                raw_metadata: None,
            },
            active_state: Some(ActiveState {
                active_stream_id: active_stream.clone(),
                active_leaf_id: active_stream.and_then(|s| prev_by_stream.get(&s).cloned()),
                model: None,
                ..Default::default()
            }),
            usage_totals: None,
            provider_bindings: None,
            sync_cursors: Some(sync_cursors),
        },
        streams,
        entries,
        artifacts,
        harness_state: Some(HarnessStateMap {
            strix: Some(strix_state),
            ..Default::default()
        }),
        fidelity_report: Some(FidelityReport {
            source_harness: Some(strix_harness),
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

/// Encodes a canonical [`AgentSession`] into a [`StrixNativeBundle`], unwrapping tunneled envelopes
/// and replaying exact `agent_messages`, `coordinator_snapshot`, `approval_history`, and
/// `vulnerabilities.json` records when originating from Strix.
pub fn encode_strix(
    session: &AgentSession,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<StrixNativeBundle>, Error> {
    let strix_harness = HarnessName::Builtin(BuiltinHarness::Strix);
    let (working, mut report) =
        if let Some(recovered) = extract_tunneled_session_for(session, &strix_harness, limits)? {
            let rep = FidelityReport {
                source_harness: Some(strix_harness.clone()),
                target_harness: Some(strix_harness.clone()),
                lossless: true,
                mode: Some(FidelityMode::Tunneled),
                degradations: Vec::new(),
            };
            (recovered, rep)
        } else {
            let mut opts = options.clone();
            opts.target_harness = strix_harness.clone();
            lower_session(session, &opts, registry)?
        };
    report.target_harness = Some(strix_harness.clone());

    let state = working
        .harness_state
        .as_ref()
        .and_then(|hs| hs.strix.clone())
        .unwrap_or_default();

    let mut agent_messages = Vec::new();
    let mut approval_history = Vec::new();
    let mut seq_counter = 1i64;

    for entry in &working.entries {
        let base = entry.base();
        if base.origin.harness == strix_harness
            && let Some(Value::Object(raw_obj)) = &base.origin.raw
        {
            if base.origin.native_type.as_deref() == Some("approval_history") {
                approval_history.push(raw_obj.clone());
                continue;
            }
            if let Ok(row) =
                serde_json::from_value::<StrixMessageRow>(Value::Object(raw_obj.clone()))
            {
                agent_messages.push(row);
                seq_counter += 1;
                continue;
            }
        }

        let agent_id = if base.stream_id == "main" {
            "agent-root".to_owned()
        } else {
            base.stream_id.clone()
        };
        let row_id = seq_counter;
        seq_counter += 1;

        match entry {
            SessionEntry::PermissionEvent(p) => {
                let mut obj = Map::new();
                obj.insert("id".to_owned(), Value::String(base.id.clone()));
                obj.insert("action".to_owned(), Value::String(p.action.clone()));
                obj.insert("allow".to_owned(), Value::Bool(p.allow.unwrap_or(true)));
                obj.insert(
                    "timestamp".to_owned(),
                    Value::String(base.timestamp.clone()),
                );
                if let Some(t) = &p.target {
                    obj.insert("target".to_owned(), Value::String(t.clone()));
                }
                approval_history.push(obj);
            }
            SessionEntry::UserMessage(u) => {
                let txt = u
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                agent_messages.push(StrixMessageRow {
                    id: row_id,
                    agent_id,
                    seq: base.seq,
                    role: "user".to_owned(),
                    content: Value::String(txt),
                    timestamp: Some(base.timestamp.clone()),
                    native_type: Some("message:user".to_owned()),
                    raw: None,
                });
            }
            SessionEntry::AssistantMessage(a) => {
                let txt = a
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text(t) => Some(t.text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let tool_calls: Vec<&ToolCallBlock> = a
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolCall(tc) => Some(tc),
                        _ => None,
                    })
                    .collect();
                let mut used_primary = false;
                if !txt.is_empty() || tool_calls.is_empty() {
                    agent_messages.push(StrixMessageRow {
                        id: row_id,
                        agent_id: agent_id.clone(),
                        seq: base.seq,
                        role: "assistant".to_owned(),
                        content: Value::String(txt),
                        timestamp: Some(base.timestamp.clone()),
                        native_type: Some("message:assistant".to_owned()),
                        raw: None,
                    });
                    used_primary = true;
                }
                for tc in tool_calls {
                    let tc_id = if used_primary {
                        let id = seq_counter;
                        seq_counter += 1;
                        id
                    } else {
                        used_primary = true;
                        row_id
                    };
                    let native_name = tc
                        .canonical_tool
                        .as_ref()
                        .and_then(|c| canonical_tool_to_native(&strix_harness, c, None))
                        .unwrap_or_else(|| tc.name.clone());
                    let mut raw_map = Map::new();
                    raw_map.insert("tool_name".to_owned(), Value::String(native_name));
                    if let Some(cid) = &tc.call_id {
                        raw_map.insert("call_id".to_owned(), Value::String(cid.clone()));
                    }
                    if let Some(args) = &tc.arguments {
                        raw_map.insert("arguments".to_owned(), Value::Object(args.clone()));
                    }
                    agent_messages.push(StrixMessageRow {
                        id: tc_id,
                        agent_id: agent_id.clone(),
                        seq: base.seq,
                        role: "assistant".to_owned(),
                        content: tc
                            .arguments
                            .clone()
                            .map(Value::Object)
                            .unwrap_or(Value::Null),
                        timestamp: Some(base.timestamp.clone()),
                        native_type: Some("function_call".to_owned()),
                        raw: Some(raw_map),
                    });
                }
            }
            SessionEntry::ToolExecution(te) => {
                let native_name = te
                    .canonical_tool
                    .as_ref()
                    .and_then(|c| canonical_tool_to_native(&strix_harness, c, None))
                    .unwrap_or_else(|| te.tool_name.clone());
                let txt = te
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
                        ToolExecutionStatus::Error | ToolExecutionStatus::Rejected
                    )
                    .then_some(true)
                });
                agent_messages.push(StrixMessageRow {
                    id: row_id,
                    agent_id,
                    seq: base.seq,
                    role: "tool".to_owned(),
                    content: Value::String(txt),
                    timestamp: Some(base.timestamp.clone()),
                    native_type: Some("function_call_output".to_owned()),
                    raw: Some(
                        json!({ "tool_name": native_name, "call_id": te.call_id, "is_error": is_err })
                            .as_object()
                            .cloned()
                            .unwrap_or_default(),
                    ),
                });
            }
            SessionEntry::Compaction(c) => {
                agent_messages.push(StrixMessageRow {
                    id: row_id,
                    agent_id,
                    seq: base.seq,
                    role: "system".to_owned(),
                    content: Value::String(c.summary.clone()),
                    timestamp: Some(base.timestamp.clone()),
                    native_type: Some("conversation_checkpoint".to_owned()),
                    raw: None,
                });
            }
            SessionEntry::Custom(cu) if cu.custom_type == TUNNEL_ENVELOPE_CUSTOM_TYPE => {
                let content = match &cu.data {
                    Some(CustomData::Tunnel(env)) => serde_json::to_value(env)
                        .map_err(|e| Error::codec("STRIX_TUNNEL_ENCODE_ERR", e.to_string()))?,
                    Some(CustomData::Json(v)) => v.clone(),
                    None => Value::Null,
                };
                agent_messages.push(StrixMessageRow {
                    id: row_id,
                    agent_id,
                    seq: base.seq,
                    role: "custom".to_owned(),
                    content,
                    timestamp: Some(base.timestamp.clone()),
                    native_type: Some(TUNNEL_ENVELOPE_CUSTOM_TYPE.to_owned()),
                    raw: None,
                });
            }
            other => {
                agent_messages.push(StrixMessageRow {
                    id: row_id,
                    agent_id,
                    seq: base.seq,
                    role: "system".to_owned(),
                    content: Value::String(format!("[{}]", other.kind())),
                    timestamp: Some(base.timestamp.clone()),
                    native_type: Some(other.kind().to_owned()),
                    raw: None,
                });
            }
        }
    }

    let vulnerabilities_json = working
        .artifacts
        .as_ref()
        .and_then(|list| list.iter().find(|a| a.kind == "vulnerability_report"))
        .and_then(|a| serde_json::to_value(&a.content).ok());

    Ok(CodecEncodeOutput {
        native: StrixNativeBundle {
            run_name: state.run_name.or(working.session.origin.native_session_id),
            native_path: working.session.origin.native_path,
            cwd: Some(working.session.workspace.cwd),
            user_instruction: state.user_instruction,
            targets_info: state.targets_info.unwrap_or_default(),
            coordinator_snapshot: state.coordinator_snapshot,
            agent_messages,
            approval_history,
            approval_history_path_hash: state.approval_history_path_hash,
            vulnerabilities_json,
            destructive_compaction_count: state.destructive_compaction_count,
        },
        fidelity_report: report,
    })
}
