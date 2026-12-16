//! Sans-I/O OpenAI Codex rollout JSONL codec (`decode_codex` / `encode_codex`).

use crate::tools::{builtin_native_to_canonical, canonical_tool_to_native};
use crate::types::{
    CodecDecodeOutput, CodecEncodeOutput, CodexNativeBundle, CodexSubagentRollout, attach_raw_line,
    codex_state_from_session, extract_tunneled_session_for, parse_jsonl_lines,
    serialize_entry_raw_line,
};
use agent_session_core::{LowerOptions, lower_session};
use agent_session_schema::{
    AgentSession, AssistantMessageEntry, BuiltinHarness, CANONICAL_SESSION_SCHEMA_ID,
    CodexHarnessState, CompactionEntry, CompactionTrigger, ContentBlock, EntryBase, EntryOrigin,
    Error, ExecutionStream, ExtensionRegistry, FidelityMode, FidelityReport, HarnessName,
    HarnessStateMap, InterAgentMessageEntry, ModelRef, ReasoningBlock, ResourceLimits,
    SPEC_VERSION, SessionEntry, SessionMetadata, SessionOrigin, StreamKind, StreamStatus,
    SystemContextEntry, SystemContextMode, SystemEventEntry, TextBlock, TokenUsage, ToolCallBlock,
    ToolExecutionEntry, ToolExecutionStatus, ToolSpec, UsageEventEntry, UserMessageDelivery,
    UserMessageEntry, UserMessageSource, WorkspaceInfo,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeSet;

fn blocks_plain_text(content: &[ContentBlock]) -> String {
    content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn annotate_codex_ui_mirrors(entries: &mut [SessionEntry]) {
    let mut primary_texts: BTreeSet<(String, bool, String)> = BTreeSet::new();
    for entry in entries.iter() {
        let is_event_channel = entry
            .base()
            .annotations
            .as_ref()
            .and_then(|a| a.get("codex_ui_channel"))
            .and_then(Value::as_str)
            == Some("event_msg");
        if is_event_channel {
            continue;
        }
        match entry {
            SessionEntry::UserMessage(u) => {
                primary_texts.insert((
                    u.base.stream_id.clone(),
                    false,
                    blocks_plain_text(&u.content),
                ));
            }
            SessionEntry::AssistantMessage(a) => {
                primary_texts.insert((
                    a.base.stream_id.clone(),
                    true,
                    blocks_plain_text(&a.content),
                ));
            }
            _ => {}
        }
    }

    for entry in entries.iter_mut() {
        let is_event_channel = entry
            .base()
            .annotations
            .as_ref()
            .and_then(|a| a.get("codex_ui_channel"))
            .and_then(Value::as_str)
            == Some("event_msg");
        if !is_event_channel {
            continue;
        }
        let key = match entry {
            SessionEntry::UserMessage(u) => Some((
                u.base.stream_id.clone(),
                false,
                blocks_plain_text(&u.content),
            )),
            SessionEntry::AssistantMessage(a) => Some((
                a.base.stream_id.clone(),
                true,
                blocks_plain_text(&a.content),
            )),
            _ => None,
        };
        if let Some(k) = key
            && primary_texts.contains(&k)
            && let Some(ann) = entry.base_mut().annotations.as_mut()
        {
            ann.insert("codex_ui_mirror".to_owned(), Value::Bool(true));
        }
    }
}

fn extract_codex_text(payload: &Value) -> Option<String> {
    if let Some(s) = payload.get("message").and_then(Value::as_str) {
        return Some(s.to_owned());
    }
    if let Some(s) = payload.get("text").and_then(Value::as_str) {
        return Some(s.to_owned());
    }
    let items = payload.get("content").and_then(Value::as_array)?;
    let mut parts = Vec::new();
    for item in items {
        if let Some(t) = item.get("text").and_then(Value::as_str) {
            parts.push(t.to_owned());
        } else if let Some(s) = item.as_str() {
            parts.push(s.to_owned());
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_codex_line(
    raw_line: &str,
    val: Value,
    stream_id: &str,
    seq: u64,
    prev_id: Option<&str>,
    native_stream_id: Option<&str>,
    fallback_ts: &str,
    session_meta_acc: &mut CodexSessionMetaAcc,
) -> Option<SessionEntry> {
    let ts = val
        .get("timestamp")
        .and_then(Value::as_str)
        .unwrap_or(fallback_ts)
        .to_owned();
    let rec_type = val.get("type").and_then(Value::as_str).unwrap_or("unknown");
    let ordinal = val.get("ordinal").and_then(Value::as_i64);
    let id = ordinal.map_or_else(
        || format!("codex-{stream_id}-{seq}"),
        |ord| {
            if stream_id == "main" {
                format!("codex-ent-{ord}")
            } else {
                format!("codex-{stream_id}-ent-{ord}")
            }
        },
    );
    let native_id = ordinal.map(|o| format!("ord-{o}"));

    let mut origin = EntryOrigin {
        harness: HarnessName::Builtin(BuiltinHarness::Codex),
        native_id,
        native_type: Some(rec_type.to_owned()),
        native_stream_id: native_stream_id.map(str::to_owned),
        native_seq: ordinal,
        raw: Some(val.clone()),
        raw_protobuf_b64: None,
        extra_fields: None,
    };
    attach_raw_line(&mut origin, raw_line);

    let base = EntryBase {
        id: id.clone(),
        stream_id: stream_id.to_owned(),
        seq,
        parent_id: prev_id.map(str::to_owned),
        logical_parent_id: None,
        timestamp: ts,
        completed_at: None,
        origin,
        annotations: None,
    };

    let payload = val.get("payload").unwrap_or(&Value::Null);
    match rec_type {
        "session_meta" => {
            if session_meta_acc.session_id.is_none() {
                session_meta_acc.session_id = payload
                    .get("session_id")
                    .or_else(|| payload.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if session_meta_acc.cwd.is_none() {
                session_meta_acc.cwd = payload
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if session_meta_acc.cli_version.is_none() {
                session_meta_acc.cli_version = payload
                    .get("cli_version")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if session_meta_acc.originator.is_none() {
                session_meta_acc.originator = payload
                    .get("originator")
                    .and_then(Value::as_str)
                    .map(str::to_owned);
            }
            if let Some(p) = payload.as_object() {
                session_meta_acc.raw_metadata = Some(p.clone());
            }
            let content = payload
                .get("base_instructions")
                .and_then(|bi| bi.get("text").or(Some(bi)))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let tools_added = payload
                .get("dynamic_tools")
                .and_then(Value::as_array)
                .map(|arr| {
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
            Some(SessionEntry::SystemContext(SystemContextEntry {
                base,
                mode: SystemContextMode::Full,
                content,
                sections: None,
                tools_added,
                tools_removed: None,
                deferred_tools: None,
                epoch_seq: Some(0),
            }))
        }
        "turn_context" => {
            if let Some(m) = payload.get("model").and_then(Value::as_str) {
                session_meta_acc.model = Some(ModelRef {
                    provider: Some(
                        payload
                            .get("model_provider")
                            .and_then(Value::as_str)
                            .unwrap_or("openai")
                            .to_owned(),
                    ),
                    model_id: m.to_owned(),
                    variant: None,
                    display_name: None,
                });
            }
            Some(SessionEntry::SystemEvent(SystemEventEntry {
                base,
                subtype: "turn_context".to_owned(),
                level: Some("info".to_owned()),
                message: None,
                duration_ms: None,
                error: None,
                data: payload.as_object().cloned(),
            }))
        }
        "response_item" => {
            let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
            match ptype {
                "message" => {
                    let role = payload
                        .get("role")
                        .and_then(Value::as_str)
                        .unwrap_or("user");
                    let text = extract_codex_text(payload).unwrap_or_default();
                    if role == "assistant" {
                        Some(SessionEntry::AssistantMessage(AssistantMessageEntry {
                            base,
                            content: vec![ContentBlock::Text(TextBlock {
                                text,
                                synthetic: None,
                                ignored: None,
                            })],
                            message_id: payload
                                .get("id")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            model: session_meta_acc.model.clone(),
                            thinking_level: None,
                            stop_reason: None,
                            usage: None,
                            synthetic: None,
                            error: None,
                            snapshot_ref: None,
                        }))
                    } else {
                        let source = if text.starts_with("<environment_context>") {
                            Some(UserMessageSource::MetaInjection)
                        } else {
                            Some(UserMessageSource::Human)
                        };
                        Some(SessionEntry::UserMessage(UserMessageEntry {
                            base,
                            content: vec![ContentBlock::Text(TextBlock {
                                text,
                                synthetic: None,
                                ignored: None,
                            })],
                            source,
                            delivery: Some(UserMessageDelivery::Immediate),
                            prompt_id: None,
                            xml_envelope: None,
                            attachments: None,
                        }))
                    }
                }
                "reasoning" => {
                    let encrypted = payload
                        .get("encrypted_content")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let text = payload
                        .get("summary")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(|s| s.get("text").or(Some(s)))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    Some(SessionEntry::AssistantMessage(AssistantMessageEntry {
                        base,
                        content: vec![ContentBlock::Reasoning(ReasoningBlock {
                            text,
                            redacted: None,
                            signature: None,
                            encrypted_content: encrypted,
                            provider_metadata: None,
                            raw_thinking: None,
                        })],
                        message_id: None,
                        model: session_meta_acc.model.clone(),
                        thinking_level: None,
                        stop_reason: None,
                        usage: None,
                        synthetic: None,
                        error: None,
                        snapshot_ref: None,
                    }))
                }
                "function_call" | "local_shell_call" => {
                    let tool_name = payload
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("exec_command")
                        .to_owned();
                    let call_id = payload
                        .get("call_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let arguments_raw = payload
                        .get("arguments")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let arguments = arguments_raw
                        .as_deref()
                        .and_then(|raw| serde_json::from_str::<Map<String, Value>>(raw).ok())
                        .or_else(|| payload.get("arguments").and_then(Value::as_object).cloned());
                    let canonical_tool =
                        builtin_native_to_canonical(BuiltinHarness::Codex, &tool_name)
                            .map(agent_session_schema::CanonicalToolName::Builtin);
                    Some(SessionEntry::AssistantMessage(AssistantMessageEntry {
                        base,
                        content: vec![ContentBlock::ToolCall(ToolCallBlock {
                            call_id,
                            name: tool_name,
                            canonical_tool,
                            arguments,
                            arguments_raw,
                            server_name: None,
                            provider_executed: None,
                            provider_metadata: None,
                        })],
                        message_id: None,
                        model: session_meta_acc.model.clone(),
                        thinking_level: None,
                        stop_reason: Some("tool_calls".to_owned()),
                        usage: None,
                        synthetic: None,
                        error: None,
                        snapshot_ref: None,
                    }))
                }
                "function_call_output" | "local_shell_call_output" => {
                    let tool_name = payload
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("exec_command")
                        .to_owned();
                    let canonical_tool =
                        builtin_native_to_canonical(BuiltinHarness::Codex, &tool_name)
                            .map(agent_session_schema::CanonicalToolName::Builtin);
                    let output_text = payload
                        .get("output")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned();
                    let is_err = payload.get("is_error").and_then(Value::as_bool);
                    Some(SessionEntry::ToolExecution(ToolExecutionEntry {
                        base,
                        call_id: payload
                            .get("call_id")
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
                        content: Some(vec![ContentBlock::Text(TextBlock {
                            text: output_text,
                            synthetic: None,
                            ignored: None,
                        })]),
                        structured_output: None,
                        duration_ms: None,
                        server_name: None,
                    }))
                }
                _ => Some(SessionEntry::SystemEvent(SystemEventEntry {
                    base,
                    subtype: format!("response_item:{ptype}"),
                    level: Some("info".to_owned()),
                    message: None,
                    duration_ms: None,
                    error: None,
                    data: payload.as_object().cloned(),
                })),
            }
        }
        "event_msg" => {
            let ptype = payload.get("type").and_then(Value::as_str).unwrap_or("");
            match ptype {
                "user_message" => {
                    let mut b = base;
                    let mut ann = Map::new();
                    ann.insert(
                        "codex_ui_channel".to_owned(),
                        Value::String("event_msg".to_owned()),
                    );
                    b.annotations = Some(ann);
                    let text = extract_codex_text(payload).unwrap_or_default();
                    Some(SessionEntry::UserMessage(UserMessageEntry {
                        base: b,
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
                    }))
                }
                "agent_message" => {
                    let mut b = base;
                    let mut ann = Map::new();
                    ann.insert(
                        "codex_ui_channel".to_owned(),
                        Value::String("event_msg".to_owned()),
                    );
                    b.annotations = Some(ann);
                    let text = extract_codex_text(payload).unwrap_or_default();
                    Some(SessionEntry::AssistantMessage(AssistantMessageEntry {
                        base: b,
                        content: vec![ContentBlock::Text(TextBlock {
                            text,
                            synthetic: None,
                            ignored: None,
                        })],
                        message_id: None,
                        model: session_meta_acc.model.clone(),
                        thinking_level: None,
                        stop_reason: Some("end_turn".to_owned()),
                        usage: None,
                        synthetic: None,
                        error: None,
                        snapshot_ref: None,
                    }))
                }
                "token_count" => {
                    let info = payload.get("info").unwrap_or(payload);
                    let last = info.get("last_token_usage").unwrap_or(info);
                    let usage = parse_codex_token_usage(last);
                    let cum = info.get("total_token_usage").map(parse_codex_token_usage);
                    Some(SessionEntry::UsageEvent(UsageEventEntry {
                        base,
                        usage_kind: "token_count".to_owned(),
                        model: session_meta_acc.model.clone(),
                        usage,
                        cumulative_usage: cum,
                        note: Some("event_msg.token_count".to_owned()),
                    }))
                }
                "inter_agent_communication" => {
                    Some(SessionEntry::InterAgentMessage(InterAgentMessageEntry {
                        base,
                        from_stream_id: payload
                            .get("from")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        to_stream_id: payload.get("to").and_then(Value::as_str).map(str::to_owned),
                        priority: None,
                        trigger_turn: payload.get("trigger_turn").and_then(Value::as_bool),
                        content: extract_codex_text(payload).unwrap_or_default(),
                        read: None,
                    }))
                }
                _ => Some(SessionEntry::SystemEvent(SystemEventEntry {
                    base,
                    subtype: format!("event_msg:{ptype}"),
                    level: Some("info".to_owned()),
                    message: None,
                    duration_ms: None,
                    error: None,
                    data: payload.as_object().cloned(),
                })),
            }
        }
        "token_usage_record" => Some(SessionEntry::UsageEvent(UsageEventEntry {
            base,
            usage_kind: "turn_usage".to_owned(),
            model: session_meta_acc.model.clone(),
            usage: parse_codex_token_usage(payload.get("last_token_usage").unwrap_or(payload)),
            cumulative_usage: payload
                .get("total_token_usage")
                .map(parse_codex_token_usage),
            note: Some("codex_token_usage_record".to_owned()),
        })),
        "compacted" => Some(SessionEntry::Compaction(CompactionEntry {
            base,
            trigger: CompactionTrigger::Auto,
            summary: payload
                .get("summary")
                .or_else(|| payload.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("Codex compaction checkpoint")
                .to_owned(),
            recent: None,
            first_kept_entry_id: None,
            replacement_entries: payload
                .get("replacement_history")
                .and_then(Value::as_array)
                .cloned(),
            pre_tokens: payload.get("pre_tokens").and_then(Value::as_u64),
            post_tokens: payload.get("post_tokens").and_then(Value::as_u64),
            window_id: None,
            window_number: None,
            system_checkpoint: None,
            usage: None,
            details: None,
            from_extension: None,
        })),
        "inter_agent_communication" => {
            Some(SessionEntry::InterAgentMessage(InterAgentMessageEntry {
                base,
                from_stream_id: payload
                    .get("from_agent")
                    .or_else(|| payload.get("from"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                to_stream_id: payload
                    .get("to_agent")
                    .or_else(|| payload.get("to"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                priority: None,
                trigger_turn: payload.get("trigger_turn").and_then(Value::as_bool),
                content: extract_codex_text(payload).unwrap_or_default(),
                read: None,
            }))
        }
        _ => Some(SessionEntry::SystemEvent(SystemEventEntry {
            base,
            subtype: rec_type.to_owned(),
            level: Some("info".to_owned()),
            message: None,
            duration_ms: None,
            error: None,
            data: payload.as_object().cloned(),
        })),
    }
}

fn parse_codex_token_usage(obj: &Value) -> TokenUsage {
    TokenUsage {
        input_tokens: obj.get("input_tokens").and_then(Value::as_u64),
        output_tokens: obj.get("output_tokens").and_then(Value::as_u64),
        reasoning_tokens: obj.get("reasoning_output_tokens").and_then(Value::as_u64),
        cache_read_tokens: obj
            .get("cached_input_tokens")
            .or_else(|| obj.get("cache_read_tokens"))
            .and_then(Value::as_u64),
        cache_write_tokens: None,
        cached_input_tokens: obj.get("cached_input_tokens").and_then(Value::as_u64),
        total_tokens: obj.get("total_tokens").and_then(Value::as_u64),
        cost_usd: None,
        cost_breakdown: None,
    }
}

#[derive(Default)]
struct CodexSessionMetaAcc {
    session_id: Option<String>,
    cwd: Option<String>,
    cli_version: Option<String>,
    originator: Option<String>,
    model: Option<ModelRef>,
    raw_metadata: Option<Map<String, Value>>,
}

/// Decodes a pure in-memory [`CodexNativeBundle`] into a canonical [`AgentSession`] plus any
/// trailing [`IncompleteTail`] EOF watermark without touching OS files.
pub fn decode_codex(
    bundle: &CodexNativeBundle,
    limits: &ResourceLimits,
) -> Result<CodecDecodeOutput, Error> {
    let parsed_main = parse_jsonl_lines(&bundle.rollout_jsonl, limits)?;
    let fallback_ts = "1970-01-01T00:00:00Z";
    let mut acc = CodexSessionMetaAcc::default();
    let mut entries = Vec::with_capacity(parsed_main.lines.len());

    let mut prev_id: Option<String> = None;
    for (seq, (raw_line, val)) in parsed_main.lines.into_iter().enumerate() {
        let seq_u64 = u64::try_from(seq).unwrap_or(u64::MAX);
        if let Some(entry) = decode_codex_line(
            &raw_line,
            val,
            "main",
            seq_u64,
            prev_id.as_deref(),
            bundle.rollout_id.as_deref(),
            fallback_ts,
            &mut acc,
        ) {
            prev_id = Some(entry.base().id.clone());
            entries.push(entry);
        }
    }

    let main_leaf = prev_id.clone();
    let mut streams = vec![ExecutionStream {
        id: "main".to_owned(),
        kind: StreamKind::Main,
        parent_stream_id: None,
        spawned_by_entry_id: None,
        spawned_by_tool_call_id: None,
        depth: Some(0),
        name: Some("Root Codex Thread".to_owned()),
        role: Some("default".to_owned()),
        nickname: None,
        agent_path: Some("/main".to_owned()),
        status: Some(StreamStatus::Idle),
        wait_kind: None,
        active_leaf_id: main_leaf.clone(),
        model: acc.model.clone(),
        fork_lineage: None,
        raw_metadata: None,
    }];

    for sub in &bundle.subagent_rollouts {
        let parsed_sub = parse_jsonl_lines(&sub.rollout_jsonl, limits)?;
        let mut sub_prev: Option<String> = None;
        let mut sub_acc = CodexSessionMetaAcc::default();
        for (raw_line, val) in parsed_sub.lines {
            let seq_u64 = u64::try_from(entries.len()).unwrap_or(u64::MAX);
            if let Some(entry) = decode_codex_line(
                &raw_line,
                val,
                &sub.stream_id,
                seq_u64,
                sub_prev.as_deref(),
                sub.rollout_id.as_deref(),
                fallback_ts,
                &mut sub_acc,
            ) {
                sub_prev = Some(entry.base().id.clone());
                entries.push(entry);
            }
        }
        let mut raw_meta = Map::new();
        if let Some(rid) = &sub.rollout_id {
            raw_meta.insert("rollout_id".to_owned(), Value::String(rid.clone()));
        }
        streams.push(ExecutionStream {
            id: sub.stream_id.clone(),
            kind: StreamKind::Subagent,
            parent_stream_id: Some("main".to_owned()),
            spawned_by_entry_id: sub.spawned_by_entry_id.clone(),
            spawned_by_tool_call_id: sub.spawned_by_tool_call_id.clone(),
            depth: Some(1),
            name: sub.nickname.clone().or_else(|| Some(sub.stream_id.clone())),
            role: sub.role.clone(),
            nickname: sub.nickname.clone(),
            agent_path: sub.agent_path.clone(),
            status: Some(StreamStatus::Completed),
            wait_kind: None,
            active_leaf_id: sub_prev,
            model: sub_acc.model,
            fork_lineage: None,
            raw_metadata: if raw_meta.is_empty() {
                None
            } else {
                Some(raw_meta)
            },
        });
    }

    annotate_codex_ui_mirrors(&mut entries);

    let created_at = entries
        .first()
        .map_or_else(|| fallback_ts.to_owned(), |e| e.base().timestamp.clone());
    let updated_at = entries.last().map(|e| e.base().timestamp.clone());

    let native_session_id = bundle
        .rollout_id
        .clone()
        .or(acc.session_id)
        .unwrap_or_else(|| "codex-unknown".to_owned());
    let session_id = format!("as-codex-{native_session_id}");
    let cwd = acc
        .cwd
        .or_else(|| bundle.cwd.clone())
        .unwrap_or_else(|| "/".to_owned());

    let codex_state = CodexHarnessState {
        rollout_id: Some(native_session_id.clone()),
        compressed_zst: Some(bundle.compressed_zst),
        history_mode: bundle.history_mode.clone(),
        account_scoped: None,
        creator_user_id: None,
        creator_account_id: None,
        originator: acc.originator,
        state_db_thread: bundle.state_db_thread.clone(),
        thread_history_projection_state: bundle.thread_history_projection_state.clone(),
        session_index_entries: bundle.session_index_entries.clone(),
    };

    let session = AgentSession {
        schema_uri: Some(CANONICAL_SESSION_SCHEMA_ID.to_owned()),
        spec_version: SPEC_VERSION.to_owned(),
        extensions: None,
        session: SessionMetadata {
            id: session_id,
            title: None,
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
                harness: HarnessName::Builtin(BuiltinHarness::Codex),
                harness_version: acc.cli_version,
                schema_version: Some("rollout-v1".to_owned()),
                surface: Some("cli".to_owned()),
                native_session_id: Some(native_session_id),
                native_path: bundle.native_path.clone(),
                parent_session_ref: None,
                raw_metadata: acc.raw_metadata,
            },
            active_state: Some(agent_session_schema::ActiveState {
                active_stream_id: Some("main".to_owned()),
                active_leaf_id: main_leaf,
                model: acc.model,
                ..Default::default()
            }),
            usage_totals: None,
            provider_bindings: None,
            sync_cursors: None,
        },
        streams,
        entries,
        artifacts: None,
        harness_state: Some(HarnessStateMap {
            codex: Some(codex_state),
            ..Default::default()
        }),
        fidelity_report: Some(FidelityReport {
            source_harness: Some(HarnessName::Builtin(BuiltinHarness::Codex)),
            target_harness: None,
            lossless: true,
            mode: Some(FidelityMode::SameHarness),
            degradations: Vec::new(),
        }),
    };

    Ok(CodecDecodeOutput {
        session,
        incomplete_tail: parsed_main.incomplete_tail,
    })
}

fn synthesize_codex_lines(
    entry: &SessionEntry,
    ordinal: u64,
    cwd: &str,
) -> Result<Vec<String>, Error> {
    let ts = &entry.base().timestamp;
    let codex_harness = HarnessName::Builtin(BuiltinHarness::Codex);
    let mut lines = Vec::new();
    match entry {
        SessionEntry::SystemContext(sc) => {
            let tools: Vec<Value> = sc
                .tools_added
                .as_ref()
                .map(|list| {
                    list.iter()
                        .map(|t| {
                            let native = canonical_tool_to_native(
                                &codex_harness,
                                &agent_session_schema::CanonicalToolName::parse(&t.name).unwrap_or(
                                    agent_session_schema::CanonicalToolName::Builtin(
                                        agent_session_schema::BuiltinCanonicalTool::Shell,
                                    ),
                                ),
                                None,
                            )
                            .unwrap_or_else(|| t.name.clone());
                            json!({ "name": native })
                        })
                        .collect()
                })
                .unwrap_or_default();
            let line = json!({
                "timestamp": ts,
                "ordinal": ordinal,
                "type": "session_meta",
                "payload": {
                    "cwd": cwd,
                    "base_instructions": { "text": sc.content.as_deref().unwrap_or("") },
                    "dynamic_tools": tools
                }
            });
            lines.push(
                serde_json::to_string(&line)
                    .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
            );
        }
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
            let line = json!({
                "timestamp": ts,
                "ordinal": ordinal,
                "type": "response_item",
                "payload": {
                    "type": "message",
                    "role": "user",
                    "content": [{ "type": "input_text", "text": text }]
                }
            });
            lines.push(
                serde_json::to_string(&line)
                    .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
            );
        }
        SessionEntry::AssistantMessage(a) => {
            let mut sub_ord = ordinal;
            for block in &a.content {
                match block {
                    ContentBlock::Text(t) => {
                        let line = json!({
                            "timestamp": ts,
                            "ordinal": sub_ord,
                            "type": "response_item",
                            "payload": {
                                "type": "message",
                                "role": "assistant",
                                "content": [{ "type": "output_text", "text": t.text }]
                            }
                        });
                        lines.push(
                            serde_json::to_string(&line)
                                .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
                        );
                        sub_ord += 1;
                    }
                    ContentBlock::ToolCall(tc) => {
                        let mapped_name = tc
                            .canonical_tool
                            .as_ref()
                            .and_then(|c| canonical_tool_to_native(&codex_harness, c, None))
                            .unwrap_or_else(|| tc.name.clone());
                        let line = json!({
                            "timestamp": ts,
                            "ordinal": sub_ord,
                            "type": "response_item",
                            "payload": {
                                "type": "function_call",
                                "call_id": tc.call_id,
                                "name": mapped_name,
                                "arguments": tc.arguments_raw.clone().or_else(|| tc.arguments.as_ref().and_then(|m| serde_json::to_string(m).ok())).unwrap_or_default()
                            }
                        });
                        lines.push(
                            serde_json::to_string(&line)
                                .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
                        );
                        sub_ord += 1;
                    }
                    ContentBlock::Reasoning(r) => {
                        if let Some(txt) = &r.text {
                            let line = json!({
                                "timestamp": ts,
                                "ordinal": sub_ord,
                                "type": "response_item",
                                "payload": {
                                    "type": "reasoning",
                                    "summary": [{ "type": "summary_text", "text": txt }]
                                }
                            });
                            lines
                                .push(serde_json::to_string(&line).map_err(|e| {
                                    Error::codec("CODEX_ENCODE_ERR", e.to_string())
                                })?);
                            sub_ord += 1;
                        }
                    }
                    _ => {}
                }
            }
            if lines.is_empty() {
                let line = json!({
                    "timestamp": ts,
                    "ordinal": ordinal,
                    "type": "response_item",
                    "payload": { "type": "message", "role": "assistant", "content": [] }
                });
                lines.push(
                    serde_json::to_string(&line)
                        .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
                );
            }
        }
        SessionEntry::ToolExecution(te) => {
            let output_text = te
                .content
                .as_ref()
                .map(|blocks| {
                    blocks
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text(t) => Some(t.text.as_str()),
                            _ => None,
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .or_else(|| {
                    te.structured_output.as_ref().map(|so| match so {
                        agent_session_schema::StructuredOutputValue::Text(s) => s.clone(),
                        agent_session_schema::StructuredOutputValue::Structured(obj) => {
                            serde_json::to_string(obj).unwrap_or_default()
                        }
                    })
                })
                .unwrap_or_default();
            let line = json!({
                "timestamp": ts,
                "ordinal": ordinal,
                "type": "response_item",
                "payload": {
                    "type": "function_call_output",
                    "call_id": te.call_id,
                    "output": output_text,
                    "is_error": te.is_error
                }
            });
            lines.push(
                serde_json::to_string(&line)
                    .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
            );
        }
        SessionEntry::Compaction(c) => {
            let line = json!({
                "timestamp": ts,
                "ordinal": ordinal,
                "type": "compacted",
                "payload": {
                    "summary": c.summary,
                    "replacement_history": c.replacement_entries
                }
            });
            lines.push(
                serde_json::to_string(&line)
                    .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
            );
        }
        SessionEntry::UsageEvent(u) => {
            let line = json!({
                "timestamp": ts,
                "ordinal": ordinal,
                "type": "token_usage_record",
                "payload": { "last_token_usage": u.usage, "total_token_usage": u.cumulative_usage }
            });
            lines.push(
                serde_json::to_string(&line)
                    .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
            );
        }
        SessionEntry::InterAgentMessage(im) => {
            let line = json!({
                "timestamp": ts,
                "ordinal": ordinal,
                "type": "inter_agent_communication",
                "payload": { "from": im.from_stream_id, "to": im.to_stream_id, "message": im.content, "trigger_turn": im.trigger_turn }
            });
            lines.push(
                serde_json::to_string(&line)
                    .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
            );
        }
        SessionEntry::SystemEvent(se) => {
            let line = json!({
                "timestamp": ts,
                "ordinal": ordinal,
                "type": se.subtype,
                "payload": se.data
            });
            lines.push(
                serde_json::to_string(&line)
                    .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
            );
        }
        SessionEntry::Custom(_) => {}
        _ => {
            let summary = serde_json::to_value(entry).unwrap_or(Value::Null);
            let line = json!({
                "timestamp": ts,
                "ordinal": ordinal,
                "type": "event_msg",
                "payload": { "type": "agent_session_lowered", "kind": entry.kind(), "data": summary }
            });
            lines.push(
                serde_json::to_string(&line)
                    .map_err(|e| Error::codec("CODEX_ENCODE_ERR", e.to_string()))?,
            );
        }
    }
    Ok(lines)
}

/// Encodes a canonical [`AgentSession`] into a pure in-memory [`CodexNativeBundle`] with
/// lossless byte-exact replay for native Codex entries and `lower_session` semantic projection
/// for foreign entries.
pub fn encode_codex(
    session: &AgentSession,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<CodexNativeBundle>, Error> {
    let codex_harness = HarnessName::Builtin(BuiltinHarness::Codex);
    let (working, mut report) =
        if let Some(recovered) = extract_tunneled_session_for(session, &codex_harness, limits)? {
            let rep = FidelityReport {
                source_harness: Some(codex_harness.clone()),
                target_harness: Some(codex_harness.clone()),
                lossless: true,
                mode: Some(FidelityMode::Tunneled),
                degradations: Vec::new(),
            };
            (recovered, rep)
        } else {
            let mut codex_opts = options.clone();
            codex_opts.target_harness = codex_harness.clone();
            lower_session(session, &codex_opts, registry)?
        };
    report.target_harness = Some(codex_harness.clone());

    let state = codex_state_from_session(&working);
    let mut main_lines = Vec::new();
    let mut subagent_lines: std::collections::BTreeMap<String, Vec<String>> =
        std::collections::BTreeMap::new();

    for entry in &working.entries {
        let is_main = entry.base().stream_id == "main"
            || working
                .streams
                .iter()
                .find(|s| s.id == entry.base().stream_id)
                .is_some_and(|s| s.kind == StreamKind::Main);

        let lines_for_entry = if entry.base().origin.harness == codex_harness
            && let Some(raw_line) = serialize_entry_raw_line(&entry.base().origin)?
        {
            vec![raw_line]
        } else {
            synthesize_codex_lines(entry, entry.base().seq, &working.session.workspace.cwd)?
        };

        if is_main {
            main_lines.extend(lines_for_entry);
        } else {
            subagent_lines
                .entry(entry.base().stream_id.clone())
                .or_default()
                .extend(lines_for_entry);
        }
    }

    let rollout_jsonl = if main_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", main_lines.join("\n"))
    };

    let mut subagent_rollouts = Vec::new();
    for stream in &working.streams {
        if stream.kind == StreamKind::Main {
            continue;
        }
        let lines = subagent_lines.remove(&stream.id).unwrap_or_default();
        if lines.is_empty() {
            continue;
        }
        let rollout_id = stream
            .raw_metadata
            .as_ref()
            .and_then(|m| m.get("rollout_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        subagent_rollouts.push(CodexSubagentRollout {
            stream_id: stream.id.clone(),
            rollout_id,
            agent_path: stream.agent_path.clone(),
            role: stream.role.clone(),
            nickname: stream.nickname.clone(),
            spawned_by_entry_id: stream.spawned_by_entry_id.clone(),
            spawned_by_tool_call_id: stream.spawned_by_tool_call_id.clone(),
            rollout_jsonl: format!("{}\n", lines.join("\n")),
        });
    }

    Ok(CodecEncodeOutput {
        native: CodexNativeBundle {
            rollout_jsonl,
            compressed_zst: state.compressed_zst.unwrap_or(false),
            rollout_id: state
                .rollout_id
                .or_else(|| working.session.origin.native_session_id.clone()),
            native_path: working.session.origin.native_path.clone(),
            cwd: Some(working.session.workspace.cwd.clone()),
            history_mode: state.history_mode,
            state_db_thread: state.state_db_thread,
            thread_history_projection_state: state.thread_history_projection_state,
            session_index_entries: state.session_index_entries,
            subagent_rollouts,
        },
        fidelity_report: report,
    })
}
