//! Sans-I/O Google Antigravity (`agy`) codec preserving Protobuf wire bytes bit-for-bit,
//! `GENERIC`-to-`tool_calls` correlation (`LostToolCallIdLink`), `transcript_full.jsonl`
//! untruncated resolution annotations, and `brain/*.md` external artifacts.

use crate::proto_wire::ProtoMessage;
use crate::tools::{builtin_native_to_canonical, canonical_tool_to_native};
use crate::types::{CodecDecodeOutput, CodecEncodeOutput, extract_tunneled_session_for};
use agent_session_core::{LowerOptions, lower_session};
use agent_session_schema::{
    ActiveState, AgentSession, AgyHarnessState, ArtifactContent, ArtifactEncoding,
    AssistantMessageEntry, BuiltinDegradationCode, BuiltinHarness, CANONICAL_SESSION_SCHEMA_ID,
    CanonicalToolName, ContentBlock, CustomData, CustomEntry, DegradationCode, DegradationNotice,
    EntryBase, EntryOrigin, Error, ExecutionStream, ExtensionRegistry, ExternalArtifact,
    FidelityMode, FidelityReport, HarnessName, HarnessStateMap, ModelRef, PermissionEventEntry,
    PermissionScope, PlanEntry, PlanFormat, ReasoningBlock, ResourceLimits, SPEC_VERSION,
    SessionEntry, SessionMetadata, SessionOrigin, StreamKind, StreamStatus, SystemEventEntry,
    TUNNEL_ENVELOPE_CUSTOM_TYPE, TextBlock, ToolCallBlock, ToolExecutionEntry, ToolExecutionStatus,
    UserMessageDelivery, UserMessageEntry, UserMessageSource, WorkspaceInfo,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, VecDeque};

/// Indexed metadata/executor/parent/battle-mode blob associated with an AGY trajectory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct AgyIndexedBlob {
    /// Zero-based or step-aligned blob index.
    pub idx: i64,
    /// Standard Base64 encoded protobuf bytes.
    pub data_b64: String,
}

/// Single step row decoded from or encoded into an AGY `.pb` trajectory container.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AgyStepRecord {
    /// Step sequence ordinal.
    pub step_index: u64,
    /// Optional explicit native step identifier (falls back to `step_index` string when absent).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_id: Option<String>,
    /// Native AGY step kind (`USER_INPUT`, `PLANNER_RESPONSE`, `GENERIC`, `TrajectoryPermissions`, etc.).
    pub step_type: String,
    /// Optional step start timestamp (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// Optional step completion timestamp (RFC 3339).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    /// Execution stream identifier (`"main"` when omitted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_id: Option<String>,
    /// Exact Protobuf wire bytes preserving Proto3 zero defaults and unknown fields bit-for-bit.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_protobuf: Vec<u8>,
    /// Mirror JSON fields associated with the step (status/planner/tool metadata).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Map<String, Value>>,
    /// Optional untruncated text/payload resolved from `.system_generated/logs/transcript_full.jsonl`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_full_override: Option<Value>,
}

/// Brain markdown artifact stored alongside an AGY conversation (`brain/<id>/*.md`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AgyBrainArtifact {
    /// Stable canonical artifact ID.
    pub id: String,
    /// Path relative to the AGY app-data root.
    pub relative_path: String,
    /// Optional AGY artifact type tag (e.g. `ARTIFACT_TYPE_IMPLEMENTATION_PLAN`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_type: Option<String>,
    /// Optional markdown heading or title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional plan approval status (`draft`, `approved`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// UTF-8 markdown content.
    pub content: String,
    /// Optional creation timestamp for plan projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    /// Extra artifact metadata map.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Map<String, Value>>,
}

/// In-memory Antigravity (`agy`) bundle decoded from SQLite/pb/brain state without filesystem I/O.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct AgyNativeBundle {
    /// Cascade / conversation UUID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// Native file path hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_path: Option<String>,
    /// Workspace working directory fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// AGY storage directory kind (`antigravity-cli`, `antigravity`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_data_dir: Option<String>,
    /// AGY UI surface (`cli`, `ide`, `desktop`, etc.).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    /// Decoded `trajectory_meta` object.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trajectory_meta: Option<Map<String, Value>>,
    /// Decoded SQLite summary row metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary_row: Option<Map<String, Value>>,
    /// Exact raw summary protobuf wire bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_summary_protobuf: Option<Vec<u8>>,
    /// Ordered trajectory step records.
    #[serde(default)]
    pub steps: Vec<AgyStepRecord>,
    /// Indexed `gen_metadata` wire blobs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gen_metadata_blobs: Vec<AgyIndexedBlob>,
    /// Indexed `executor_metadata` wire blobs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub executor_metadata_blobs: Vec<AgyIndexedBlob>,
    /// Indexed `parent_references` wire blobs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parent_references_blobs: Vec<AgyIndexedBlob>,
    /// Optional raw `trajectory_metadata` bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trajectory_metadata_blob: Option<Vec<u8>>,
    /// Indexed `battle_mode_infos` blobs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub battle_mode_infos_blobs: Vec<AgyIndexedBlob>,
    /// Optional textproto title annotation (`annotations/*.pbtxt`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation_title_pbtxt: Option<String>,
    /// Signals truncated JSONL mirror output needing `transcript_full.jsonl` overlay or sequential link recovery.
    #[serde(default)]
    pub has_truncated_mirror: bool,
    /// Associated `brain/*.md` artifacts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub brain_artifacts: Vec<AgyBrainArtifact>,
}

#[derive(Debug, Clone)]
struct PendingAgyToolCall {
    call_id: String,
    tool_name: String,
    canonical_tool: Option<CanonicalToolName>,
    source_assistant_entry_id: String,
}

fn to_schema_blobs<T: DeserializeOwned>(blobs: &[AgyIndexedBlob]) -> Option<Vec<T>> {
    if blobs.is_empty() {
        return None;
    }
    let items: Vec<T> = blobs
        .iter()
        .filter_map(|b| {
            serde_json::to_value(b)
                .ok()
                .and_then(|v| serde_json::from_value(v).ok())
        })
        .collect();
    if items.is_empty() { None } else { Some(items) }
}

fn from_schema_blobs<T: Serialize>(blobs: &Option<Vec<T>>) -> Vec<AgyIndexedBlob> {
    blobs
        .as_ref()
        .map(|list| {
            list.iter()
                .filter_map(|b| {
                    serde_json::to_value(b)
                        .ok()
                        .and_then(|v| serde_json::from_value(v).ok())
                })
                .collect()
        })
        .unwrap_or_default()
}

fn extract_step_text(step: &AgyStepRecord, proto: &ProtoMessage) -> Option<String> {
    if let Some(ov) = &step.transcript_full_override {
        if let Some(s) = ov.as_str() {
            return Some(s.to_owned());
        }
        if let Some(s) = ov.get("text").and_then(Value::as_str) {
            return Some(s.to_owned());
        }
    }
    if let Some(p) = &step.payload {
        for key in ["text", "response", "user_response", "content", "output"] {
            if let Some(s) = p.get(key).and_then(Value::as_str) {
                return Some(s.to_owned());
            }
        }
    }
    proto.first_string(1).or_else(|| proto.first_string(2))
}

/// Decodes an in-memory [`AgyNativeBundle`] into a canonical [`AgentSession`].
///
/// Validates all Protobuf wire payloads via [`ProtoMessage::decode`], preserves exact wire bytes
/// inside `EntryOrigin.raw_protobuf_b64` and `AgyHarnessState.raw_summary_protobuf_b64`, correlates
/// `GENERIC` outputs against preceding `PLANNER_RESPONSE` tool calls, and emits
/// [`BuiltinDegradationCode::LostToolCallIdLink`] whenever an AGY output lacks an explicit call link.
pub fn decode_agy(
    bundle: &AgyNativeBundle,
    limits: &ResourceLimits,
) -> Result<CodecDecodeOutput, Error> {
    let raw_summary_protobuf_b64 = match &bundle.raw_summary_protobuf {
        Some(bytes) if !bytes.is_empty() => {
            let _ = ProtoMessage::decode(bytes, limits)?;
            Some(STANDARD.encode(bytes))
        }
        _ => None,
    };

    let mut entries = Vec::with_capacity(bundle.steps.len() + bundle.brain_artifacts.len());
    let mut pending_tools: VecDeque<PendingAgyToolCall> = VecDeque::new();
    let mut degradations: Vec<DegradationNotice> = Vec::new();
    let mut latest_model: Option<ModelRef> = None;
    let mut prev_by_stream: BTreeMap<String, String> = BTreeMap::new();
    let fallback_ts = "1970-01-01T00:00:00Z";

    for (idx, step) in bundle.steps.iter().enumerate() {
        let proto = if step.raw_protobuf.is_empty() {
            ProtoMessage::default()
        } else {
            ProtoMessage::decode(&step.raw_protobuf, limits)?
        };
        let raw_protobuf_b64 = if step.raw_protobuf.is_empty() {
            None
        } else {
            Some(STANDARD.encode(&step.raw_protobuf))
        };

        let stream_id = step.stream_id.clone().unwrap_or_else(|| "main".to_owned());
        let native_id = step
            .native_id
            .clone()
            .unwrap_or_else(|| step.step_index.to_string());
        let entry_id = format!("agy-step-{}", step.step_index);
        let parent_id = prev_by_stream.get(&stream_id).cloned();
        let ts = step
            .timestamp
            .clone()
            .unwrap_or_else(|| fallback_ts.to_owned());

        let mut extra = Map::new();
        if let Some(ov) = &step.transcript_full_override {
            extra.insert("transcript_full_override".to_owned(), ov.clone());
        }
        extra.insert(
            "agy_step_index".to_owned(),
            Value::Number(serde_json::Number::from(step.step_index)),
        );

        let origin = EntryOrigin {
            harness: HarnessName::Builtin(BuiltinHarness::Agy),
            native_id: Some(native_id),
            native_type: Some(step.step_type.clone()),
            native_stream_id: if stream_id == "main" {
                None
            } else {
                Some(stream_id.clone())
            },
            native_seq: i64::try_from(step.step_index).ok(),
            raw: step.payload.clone().map(Value::Object),
            raw_protobuf_b64,
            extra_fields: Some(extra),
        };

        let mut annotations = Map::new();
        if step.transcript_full_override.is_some() {
            annotations.insert(
                "resolved_from_transcript_full".to_owned(),
                Value::Bool(true),
            );
        }

        let base = EntryBase {
            id: entry_id.clone(),
            stream_id: stream_id.clone(),
            seq: u64::try_from(idx).unwrap_or(u64::MAX),
            parent_id,
            logical_parent_id: None,
            timestamp: ts,
            completed_at: step.completed_at.clone(),
            origin,
            annotations: if annotations.is_empty() {
                None
            } else {
                Some(annotations)
            },
        };

        let payload = step.payload.as_ref();
        let entry = match step.step_type.as_str() {
            "USER_INPUT" => {
                let text = extract_step_text(step, &proto).unwrap_or_default();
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
            }
            "PLANNER_RESPONSE" => {
                let mut content = Vec::new();
                if let Some(thinking) = payload
                    .and_then(|p| p.get("thinking").or_else(|| p.get("reasoning")))
                    .and_then(Value::as_str)
                {
                    content.push(ContentBlock::Reasoning(ReasoningBlock {
                        text: Some(thinking.to_owned()),
                        redacted: None,
                        signature: None,
                        encrypted_content: None,
                        provider_metadata: None,
                        raw_thinking: None,
                    }));
                }
                if let Some(text) = extract_step_text(step, &proto) {
                    content.push(ContentBlock::Text(TextBlock {
                        text,
                        synthetic: None,
                        ignored: None,
                    }));
                }
                if let Some(Value::Array(tool_calls)) = payload.and_then(|p| p.get("tool_calls")) {
                    for (tc_idx, tc) in tool_calls.iter().enumerate() {
                        let tool_name = tc
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or("run_command")
                            .to_owned();
                        let call_id = tc
                            .get("id")
                            .or_else(|| tc.get("call_id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                            .unwrap_or_else(|| format!("agy_call_{}_{tc_idx}", step.step_index));
                        let canonical_tool =
                            builtin_native_to_canonical(BuiltinHarness::Agy, &tool_name)
                                .map(CanonicalToolName::Builtin);
                        let args_obj = tc
                            .get("arguments")
                            .and_then(Value::as_object)
                            .cloned()
                            .or_else(|| {
                                tc.get("arguments_json")
                                    .and_then(Value::as_str)
                                    .and_then(|s| {
                                        serde_json::from_str::<Map<String, Value>>(s).ok()
                                    })
                            });
                        pending_tools.push_back(PendingAgyToolCall {
                            call_id: call_id.clone(),
                            tool_name: tool_name.clone(),
                            canonical_tool: canonical_tool.clone(),
                            source_assistant_entry_id: entry_id.clone(),
                        });
                        content.push(ContentBlock::ToolCall(ToolCallBlock {
                            call_id: Some(call_id),
                            name: tool_name,
                            canonical_tool,
                            arguments: args_obj,
                            arguments_raw: tc
                                .get("arguments_json")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            server_name: None,
                            provider_executed: None,
                            provider_metadata: None,
                        }));
                    }
                }
                let model = payload
                    .and_then(|p| p.get("model"))
                    .and_then(Value::as_str)
                    .map(|m| ModelRef {
                        provider: Some("google".to_owned()),
                        model_id: m.to_owned(),
                        variant: None,
                        display_name: None,
                    });
                if model.is_some() {
                    latest_model = model.clone();
                }
                SessionEntry::AssistantMessage(AssistantMessageEntry {
                    base,
                    content,
                    message_id: None,
                    model,
                    thinking_level: None,
                    stop_reason: payload
                        .and_then(|p| p.get("stop_reason"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    usage: None,
                    synthetic: None,
                    error: None,
                    snapshot_ref: None,
                })
            }
            "TrajectoryPermissions" => {
                let action = payload
                    .and_then(|p| p.get("action").or_else(|| p.get("tool")))
                    .and_then(Value::as_str)
                    .unwrap_or("run_command")
                    .to_owned();
                let target = payload
                    .and_then(|p| p.get("target").or_else(|| p.get("path")))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let is_directory = payload
                    .and_then(|p| p.get("is_directory"))
                    .and_then(Value::as_bool);
                let allow = payload
                    .and_then(|p| p.get("allow"))
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let scope = match payload.and_then(|p| p.get("scope")).and_then(Value::as_str) {
                    Some("conversation") | Some("session") => PermissionScope::Conversation,
                    Some("global") => PermissionScope::Global,
                    Some("once") => PermissionScope::Once,
                    _ => PermissionScope::Workspace,
                };
                let rule_source = payload
                    .and_then(|p| p.get("rule_source"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                SessionEntry::PermissionEvent(PermissionEventEntry {
                    base,
                    action,
                    target,
                    is_directory,
                    allow: Some(allow),
                    scope: Some(scope),
                    user_deny_instruction: None,
                    summary: None,
                    content: None,
                    rule_source,
                })
            }
            "GENERIC" => {
                let explicit_call_id = payload
                    .and_then(|p| p.get("call_id").or_else(|| p.get("tool_call_id")))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                let matched_pending = match &explicit_call_id {
                    Some(cid) => pending_tools
                        .iter()
                        .position(|p| &p.call_id == cid)
                        .and_then(|pos| pending_tools.remove(pos)),
                    None => pending_tools.pop_front(),
                };
                let ambiguous_mirror = explicit_call_id.is_none()
                    || (bundle.has_truncated_mirror && pending_tools.len() > 1);
                if ambiguous_mirror {
                    degradations.push(DegradationNotice {
                        code: DegradationCode::Builtin(BuiltinDegradationCode::LostToolCallIdLink),
                        message: format!(
                            "AGY GENERIC step '{}' inferred tool call correlation sequentially",
                            step.step_index
                        ),
                        entry_id: Some(entry_id.clone()),
                        stream_id: Some(stream_id.clone()),
                    });
                }

                let call_id = explicit_call_id
                    .or_else(|| matched_pending.as_ref().map(|m| m.call_id.clone()));
                let tool_name = payload
                    .and_then(|p| p.get("tool_name").or_else(|| p.get("name")))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .or_else(|| matched_pending.as_ref().map(|m| m.tool_name.clone()))
                    .unwrap_or_else(|| "run_command".to_owned());
                let canonical_tool = builtin_native_to_canonical(BuiltinHarness::Agy, &tool_name)
                    .map(CanonicalToolName::Builtin)
                    .or_else(|| {
                        matched_pending
                            .as_ref()
                            .and_then(|m| m.canonical_tool.clone())
                    });
                let source_assistant_entry_id = matched_pending
                    .map(|m| m.source_assistant_entry_id)
                    .or_else(|| {
                        payload
                            .and_then(|p| p.get("source_assistant_entry_id"))
                            .and_then(Value::as_str)
                            .map(str::to_owned)
                    });
                let is_err = payload
                    .and_then(|p| p.get("is_error"))
                    .and_then(Value::as_bool);
                let output_text = extract_step_text(step, &proto).unwrap_or_default();

                SessionEntry::ToolExecution(ToolExecutionEntry {
                    base,
                    call_id,
                    tool_name,
                    canonical_tool,
                    source_assistant_entry_id,
                    status: if is_err == Some(true) {
                        ToolExecutionStatus::Error
                    } else {
                        ToolExecutionStatus::Completed
                    },
                    arguments: None,
                    arguments_raw: None,
                    is_error: is_err,
                    content: Some(vec![ContentBlock::Text(TextBlock {
                        text: output_text,
                        synthetic: None,
                        ignored: None,
                    })]),
                    structured_output: None,
                    duration_ms: None,
                    server_name: None,
                })
            }
            other if other == TUNNEL_ENVELOPE_CUSTOM_TYPE => {
                let data = payload
                    .and_then(|p| p.get("tunnel").or_else(|| p.get("data")))
                    .and_then(|v| serde_json::from_value::<CustomData>(v.clone()).ok());
                SessionEntry::Custom(CustomEntry {
                    base,
                    custom_type: TUNNEL_ENVELOPE_CUSTOM_TYPE.to_owned(),
                    participates_in_context: false,
                    display: Some(false),
                    content: None,
                    data,
                })
            }
            other => SessionEntry::SystemEvent(SystemEventEntry {
                base,
                subtype: other.to_owned(),
                level: Some("info".to_owned()),
                message: extract_step_text(step, &proto),
                duration_ms: None,
                error: None,
                data: step.payload.clone(),
            }),
        };

        prev_by_stream.insert(stream_id, entry_id);
        entries.push(entry);
    }

    let mut artifacts = Vec::with_capacity(bundle.brain_artifacts.len());
    for (idx, brain) in bundle.brain_artifacts.iter().enumerate() {
        let mut meta = brain.metadata.clone().unwrap_or_default();
        if let Some(at) = &brain.artifact_type {
            meta.entry("artifactType".to_owned())
                .or_insert_with(|| Value::String(at.clone()));
        }
        let content_val: ArtifactContent =
            serde_json::from_value(Value::String(brain.content.clone())).map_err(|e| {
                Error::codec(
                    "AGY_ARTIFACT_CONTENT_ERR",
                    format!("failed building brain artifact content: {e}"),
                )
            })?;
        artifacts.push(ExternalArtifact {
            id: brain.id.clone(),
            kind: "brain_markdown".to_owned(),
            relative_path: brain.relative_path.clone(),
            mime_type: Some("text/markdown".to_owned()),
            encoding: ArtifactEncoding::Utf8,
            content: content_val,
            sha256: None,
            metadata: if meta.is_empty() { None } else { Some(meta) },
        });

        let is_plan = brain
            .artifact_type
            .as_deref()
            .is_some_and(|t| t.contains("PLAN"))
            || brain.relative_path.ends_with("implementation_plan.md");
        if is_plan {
            let parent_id = prev_by_stream.get("main").cloned();
            let entry_id = format!("agy-brain-{idx}");
            let plan_id = brain
                .relative_path
                .rsplit('/')
                .next()
                .unwrap_or(&brain.id)
                .to_owned();
            let status_str = brain.status.as_deref().unwrap_or("draft");
            let status =
                serde_json::from_value(Value::String(status_str.to_owned())).map_err(|e| {
                    Error::codec("AGY_PLAN_STATUS_ERR", format!("invalid plan status: {e}"))
                })?;
            let format: PlanFormat = serde_json::from_value(Value::String("markdown".to_owned()))
                .map_err(|e| {
                Error::codec("AGY_PLAN_FORMAT_ERR", format!("invalid plan format: {e}"))
            })?;
            let seq = u64::try_from(entries.len()).unwrap_or(u64::MAX);
            entries.push(SessionEntry::Plan(PlanEntry {
                base: EntryBase {
                    id: entry_id.clone(),
                    stream_id: "main".to_owned(),
                    seq,
                    parent_id,
                    logical_parent_id: None,
                    timestamp: brain
                        .timestamp
                        .clone()
                        .unwrap_or_else(|| fallback_ts.to_owned()),
                    completed_at: None,
                    origin: EntryOrigin {
                        harness: HarnessName::Builtin(BuiltinHarness::Agy),
                        native_id: Some(brain.id.clone()),
                        native_type: Some("brain_artifact".to_owned()),
                        native_stream_id: None,
                        native_seq: None,
                        raw: None,
                        raw_protobuf_b64: None,
                        extra_fields: None,
                    },
                    annotations: None,
                },
                plan_id: Some(plan_id),
                title: brain.title.clone(),
                status,
                format,
                content: Some(brain.content.clone()),
                items: None,
            }));
            prev_by_stream.insert("main".to_owned(), entry_id);
        }
    }

    let created_at = entries
        .first()
        .map_or_else(|| fallback_ts.to_owned(), |e| e.base().timestamp.clone());
    let updated_at = entries.last().map(|e| e.base().timestamp.clone());
    let main_leaf = prev_by_stream.get("main").cloned();
    let conv_id = bundle
        .conversation_id
        .clone()
        .or_else(|| {
            bundle
                .trajectory_meta
                .as_ref()
                .and_then(|m| m.get("conversation_id").or_else(|| m.get("trajectory_id")))
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "agy-unknown".to_owned());

    let agy_state = AgyHarnessState {
        app_data_dir: bundle.app_data_dir.clone(),
        surface: bundle.surface.clone(),
        trajectory_meta: bundle.trajectory_meta.clone(),
        summary_row: bundle.summary_row.clone(),
        raw_summary_protobuf_b64,
        gen_metadata_blobs: to_schema_blobs(&bundle.gen_metadata_blobs),
        executor_metadata_blobs: to_schema_blobs(&bundle.executor_metadata_blobs),
        parent_references_blobs: to_schema_blobs(&bundle.parent_references_blobs),
        trajectory_metadata_blob_b64: bundle
            .trajectory_metadata_blob
            .as_ref()
            .map(|b| STANDARD.encode(b)),
        battle_mode_infos_blobs: to_schema_blobs(&bundle.battle_mode_infos_blobs),
        annotation_title_pbtxt: bundle.annotation_title_pbtxt.clone(),
        has_truncated_mirror: Some(bundle.has_truncated_mirror),
    };

    let mut raw_metadata = Map::new();
    raw_metadata.insert("step_count".to_owned(), Value::from(bundle.steps.len()));

    let cwd = bundle.cwd.clone().unwrap_or_else(|| "/".to_owned());
    let session = AgentSession {
        schema_uri: Some(CANONICAL_SESSION_SCHEMA_ID.to_owned()),
        spec_version: SPEC_VERSION.to_owned(),
        extensions: None,
        session: SessionMetadata {
            id: format!("as-agy-{conv_id}"),
            title: bundle
                .summary_row
                .as_ref()
                .and_then(|r| r.get("title"))
                .and_then(Value::as_str)
                .map(str::to_owned),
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
                harness: HarnessName::Builtin(BuiltinHarness::Agy),
                harness_version: None,
                schema_version: Some("protobuf-wire-v1".to_owned()),
                surface: bundle.surface.clone().or_else(|| Some("cli".to_owned())),
                native_session_id: Some(conv_id),
                native_path: bundle.native_path.clone(),
                parent_session_ref: None,
                raw_metadata: Some(raw_metadata),
            },
            active_state: Some(ActiveState {
                active_stream_id: Some("main".to_owned()),
                active_leaf_id: main_leaf,
                model: latest_model.clone(),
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
            active_leaf_id: prev_by_stream.get("main").cloned(),
            model: latest_model,
            fork_lineage: None,
            raw_metadata: None,
        }],
        entries,
        artifacts: if artifacts.is_empty() {
            None
        } else {
            Some(artifacts)
        },
        harness_state: Some(HarnessStateMap {
            agy: Some(agy_state),
            ..Default::default()
        }),
        fidelity_report: Some(FidelityReport {
            source_harness: Some(HarnessName::Builtin(BuiltinHarness::Agy)),
            target_harness: None,
            lossless: true,
            mode: Some(FidelityMode::SameHarness),
            degradations,
        }),
    };

    Ok(CodecDecodeOutput {
        session,
        incomplete_tail: None,
    })
}

fn synthesize_step_from_entry(entry: &SessionEntry, idx: u64) -> Result<AgyStepRecord, Error> {
    let agy_harness = HarnessName::Builtin(BuiltinHarness::Agy);
    let base = entry.base();
    let mut proto = ProtoMessage::default();
    let mut payload = Map::new();

    let step_type = match entry {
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
            proto.push_string(1, &txt);
            payload.insert("text".to_owned(), Value::String(txt));
            "USER_INPUT"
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
            proto.push_varint(1, 15);
            proto.push_string(2, &txt);
            payload.insert("response".to_owned(), Value::String(txt));
            let mut tc_arr = Vec::new();
            for block in &a.content {
                if let ContentBlock::ToolCall(tc) = block {
                    let native_name = tc
                        .canonical_tool
                        .as_ref()
                        .and_then(|c| canonical_tool_to_native(&agy_harness, c, None))
                        .unwrap_or_else(|| tc.name.clone());
                    tc_arr.push(json!({
                        "id": tc.call_id,
                        "name": native_name,
                        "arguments": tc.arguments
                    }));
                }
            }
            if !tc_arr.is_empty() {
                payload.insert("tool_calls".to_owned(), Value::Array(tc_arr));
            }
            "PLANNER_RESPONSE"
        }
        SessionEntry::PermissionEvent(p) => {
            let allowed = p.allow.unwrap_or(false);
            proto.push_string(1, &p.action);
            proto.push_varint(2, u64::from(allowed));
            payload.insert("action".to_owned(), Value::String(p.action.clone()));
            payload.insert("allow".to_owned(), Value::Bool(allowed));
            if let Some(t) = &p.target {
                payload.insert("target".to_owned(), Value::String(t.clone()));
            }
            "TrajectoryPermissions"
        }
        SessionEntry::ToolExecution(te) => {
            let native_name = te
                .canonical_tool
                .as_ref()
                .and_then(|c| canonical_tool_to_native(&agy_harness, c, None))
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
            proto.push_string(1, &native_name);
            proto.push_string(2, &txt);
            if let Some(cid) = &te.call_id {
                payload.insert("call_id".to_owned(), Value::String(cid.clone()));
            }
            payload.insert("tool_name".to_owned(), Value::String(native_name));
            payload.insert("output".to_owned(), Value::String(txt));
            if let Some(err) = is_err {
                payload.insert("is_error".to_owned(), Value::Bool(err));
            }
            "GENERIC"
        }
        SessionEntry::Custom(cu) if cu.custom_type == TUNNEL_ENVELOPE_CUSTOM_TYPE => {
            let serialized = serde_json::to_value(cu)
                .map_err(|e| Error::codec("AGY_TUNNEL_ENCODE_ERR", e.to_string()))?;
            let bytes = serde_json::to_vec(&serialized)
                .map_err(|e| Error::codec("AGY_TUNNEL_ENCODE_ERR", e.to_string()))?;
            proto.push_bytes(1, bytes);
            if let Some(data) = &cu.data {
                let dv = serde_json::to_value(data)
                    .map_err(|e| Error::codec("AGY_TUNNEL_ENCODE_ERR", e.to_string()))?;
                payload.insert("tunnel".to_owned(), dv);
            }
            TUNNEL_ENVELOPE_CUSTOM_TYPE
        }
        other => {
            let txt = format!("entry:{}", other.kind());
            proto.push_string(1, &txt);
            payload.insert("kind".to_owned(), Value::String(other.kind().to_owned()));
            "SYSTEM"
        }
    };

    Ok(AgyStepRecord {
        step_index: idx,
        native_id: Some(base.id.clone()),
        step_type: step_type.to_owned(),
        timestamp: Some(base.timestamp.clone()),
        completed_at: base.completed_at.clone(),
        stream_id: Some(base.stream_id.clone()),
        raw_protobuf: proto.encode(),
        payload: Some(payload),
        transcript_full_override: None,
    })
}

/// Encodes a canonical [`AgentSession`] into an [`AgyNativeBundle`], unwrapping tunneled envelopes
/// when present, replaying exact Protobuf wire bytes for same-harness AGY entries, and synthesizing
/// AGY Protobuf steps for foreign sessions.
pub fn encode_agy(
    session: &AgentSession,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<AgyNativeBundle>, Error> {
    let agy_harness = HarnessName::Builtin(BuiltinHarness::Agy);
    let (working, mut report) =
        if let Some(recovered) = extract_tunneled_session_for(session, &agy_harness, limits)? {
            let rep = FidelityReport {
                source_harness: Some(agy_harness.clone()),
                target_harness: Some(agy_harness.clone()),
                lossless: true,
                mode: Some(FidelityMode::Tunneled),
                degradations: Vec::new(),
            };
            (recovered, rep)
        } else {
            let mut opts = options.clone();
            opts.target_harness = agy_harness.clone();
            lower_session(session, &opts, registry)?
        };
    report.target_harness = Some(agy_harness.clone());

    let state = working
        .harness_state
        .as_ref()
        .and_then(|hs| hs.agy.clone())
        .unwrap_or_default();

    let raw_summary_protobuf = match &state.raw_summary_protobuf_b64 {
        Some(b64) => Some(ProtoMessage::decode_base64(b64, limits)?.encode()),
        None => None,
    };
    let trajectory_metadata_blob = match &state.trajectory_metadata_blob_b64 {
        Some(b64) => Some(STANDARD.decode(b64).map_err(|e| {
            Error::codec(
                "AGY_TRAJECTORY_BLOB_B64_ERR",
                format!("invalid trajectory_metadata_blob_b64: {e}"),
            )
        })?),
        None => None,
    };

    let mut steps = Vec::new();
    for (idx, entry) in working.entries.iter().enumerate() {
        let base = entry.base();
        if base.origin.harness == agy_harness
            && base.origin.native_type.as_deref() == Some("brain_artifact")
        {
            continue;
        }
        if base.origin.harness == agy_harness {
            let raw_protobuf = match &base.origin.raw_protobuf_b64 {
                Some(b64) => ProtoMessage::decode_base64(b64, limits)?.encode(),
                None => Vec::new(),
            };
            let step_index = base
                .origin
                .extra_fields
                .as_ref()
                .and_then(|ef| ef.get("agy_step_index"))
                .and_then(Value::as_u64)
                .unwrap_or(u64::try_from(idx).unwrap_or(u64::MAX));
            let transcript_full_override = base
                .origin
                .extra_fields
                .as_ref()
                .and_then(|ef| ef.get("transcript_full_override"))
                .cloned();
            steps.push(AgyStepRecord {
                step_index,
                native_id: base.origin.native_id.clone(),
                step_type: base
                    .origin
                    .native_type
                    .clone()
                    .unwrap_or_else(|| "GENERIC".to_owned()),
                timestamp: Some(base.timestamp.clone()),
                completed_at: base.completed_at.clone(),
                stream_id: Some(base.stream_id.clone()),
                raw_protobuf,
                payload: base.origin.raw.as_ref().and_then(Value::as_object).cloned(),
                transcript_full_override,
            });
        } else {
            steps.push(synthesize_step_from_entry(
                entry,
                u64::try_from(idx).unwrap_or(u64::MAX),
            )?);
        }
    }

    let brain_artifacts = working
        .artifacts
        .as_ref()
        .map(|list| {
            list.iter()
                .filter(|a| a.kind == "brain_markdown")
                .map(|a| AgyBrainArtifact {
                    id: a.id.clone(),
                    relative_path: a.relative_path.clone(),
                    artifact_type: a
                        .metadata
                        .as_ref()
                        .and_then(|m| m.get("artifactType"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    title: None,
                    status: None,
                    content: serde_json::to_value(&a.content)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_default(),
                    timestamp: None,
                    metadata: a.metadata.clone(),
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(CodecEncodeOutput {
        native: AgyNativeBundle {
            conversation_id: working.session.origin.native_session_id.clone(),
            native_path: working.session.origin.native_path.clone(),
            cwd: Some(working.session.workspace.cwd.clone()),
            app_data_dir: state.app_data_dir,
            surface: state.surface,
            trajectory_meta: state.trajectory_meta,
            summary_row: state.summary_row,
            raw_summary_protobuf,
            steps,
            gen_metadata_blobs: from_schema_blobs(&state.gen_metadata_blobs),
            executor_metadata_blobs: from_schema_blobs(&state.executor_metadata_blobs),
            parent_references_blobs: from_schema_blobs(&state.parent_references_blobs),
            trajectory_metadata_blob,
            battle_mode_infos_blobs: from_schema_blobs(&state.battle_mode_infos_blobs),
            annotation_title_pbtxt: state.annotation_title_pbtxt,
            has_truncated_mirror: state.has_truncated_mirror.unwrap_or(false),
            brain_artifacts,
        },
        fidelity_report: report,
    })
}
