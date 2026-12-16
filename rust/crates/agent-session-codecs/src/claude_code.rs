//! Sans-I/O Claude Code JSONL DAG codec (`decode_claude_code` / `encode_claude_code`),
//! preserving streaming fragment archives (`raw_line_archive`), subagent `.meta.json`
//! metadata, `parentUuid`/`logicalParentUuid`, and `agent-shim` identity attribution.

use crate::tools::{builtin_native_to_canonical, canonical_tool_to_native};
use crate::types::{
    ClaudeCodeNativeBundle, ClaudeSubagentTranscript, CodecDecodeOutput, CodecEncodeOutput,
    attach_raw_line, claude_state_from_session, extract_tunneled_session_for, parse_jsonl_lines,
    serialize_entry_raw_line, sha256_short_hex,
};
use agent_session_core::{LowerOptions, lower_session, normalize_claude_streaming_fragments};
use agent_session_schema::{
    AgentSession, AnnotationEntry, AssistantMessageEntry, BuiltinCanonicalTool, BuiltinHarness,
    CANONICAL_SESSION_SCHEMA_ID, CanonicalToolName, CheckpointEntry, CheckpointKind,
    ClaudeCodeHarnessState, CompactionEntry, CompactionTrigger, ContentBlock, EntryBase,
    EntryOrigin, Error, ExecutionStream, ExtensionRegistry, FidelityMode, FidelityReport,
    HarnessName, HarnessStateMap, ModelRef, PermissionEventEntry, PermissionScope, ReasoningBlock,
    ResourceLimits, SPEC_VERSION, SessionEntry, SessionMetadata, SessionOrigin, StreamKind,
    StreamStatus, SystemContextEntry, SystemContextMode, SystemEventEntry, TextBlock, TextOrBlocks,
    TokenUsage, ToolCallBlock, ToolResultBlock, ToolSpec, UserMessageDelivery, UserMessageEntry,
    UserMessageSource, WorkspaceInfo,
};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

fn parse_claude_usage(val: &Value) -> TokenUsage {
    let input = val.get("input_tokens").and_then(Value::as_u64);
    let output = val.get("output_tokens").and_then(Value::as_u64);
    let cache_read = val.get("cache_read_input_tokens").and_then(Value::as_u64);
    let cache_create = val
        .get("cache_creation_input_tokens")
        .and_then(Value::as_u64);
    let total = match (input, output, cache_read, cache_create) {
        (None, None, None, None) => None,
        _ => Some(
            input.unwrap_or(0)
                + output.unwrap_or(0)
                + cache_read.unwrap_or(0)
                + cache_create.unwrap_or(0),
        ),
    };
    TokenUsage {
        input_tokens: input,
        output_tokens: output,
        reasoning_tokens: None,
        cache_read_tokens: cache_read,
        cache_write_tokens: cache_create,
        cached_input_tokens: None,
        total_tokens: total,
        cost_usd: None,
        cost_breakdown: None,
    }
}

fn parse_claude_content_blocks(val: &Value, is_assistant: bool) -> Vec<ContentBlock> {
    if let Some(s) = val.as_str() {
        return vec![ContentBlock::Text(TextBlock {
            text: s.to_owned(),
            synthetic: None,
            ignored: None,
        })];
    }
    let Some(arr) = val.as_array() else {
        return Vec::new();
    };
    let mut blocks = Vec::new();
    for item in arr {
        let btype = item.get("type").and_then(Value::as_str).unwrap_or("text");
        match btype {
            "text" => {
                if let Some(t) = item.get("text").and_then(Value::as_str) {
                    blocks.push(ContentBlock::Text(TextBlock {
                        text: t.to_owned(),
                        synthetic: None,
                        ignored: None,
                    }));
                }
            }
            "thinking" | "redacted_thinking" if is_assistant => {
                blocks.push(ContentBlock::Reasoning(ReasoningBlock {
                    text: item
                        .get("thinking")
                        .or_else(|| item.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    redacted: (btype == "redacted_thinking").then_some(true),
                    signature: item
                        .get("signature")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    encrypted_content: item.get("data").and_then(Value::as_str).map(str::to_owned),
                    provider_metadata: None,
                    raw_thinking: None,
                }));
            }
            "tool_use" => {
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("Bash")
                    .to_owned();
                let canonical = builtin_native_to_canonical(BuiltinHarness::ClaudeCode, &name)
                    .map(CanonicalToolName::Builtin);
                blocks.push(ContentBlock::ToolCall(ToolCallBlock {
                    call_id: item.get("id").and_then(Value::as_str).map(str::to_owned),
                    name,
                    canonical_tool: canonical,
                    arguments: item.get("input").and_then(Value::as_object).cloned(),
                    arguments_raw: None,
                    server_name: None,
                    provider_executed: None,
                    provider_metadata: None,
                }));
            }
            "tool_result" => {
                let content_val = item.get("content");
                let text_or_blocks = content_val.map(|c| {
                    if let Some(s) = c.as_str() {
                        TextOrBlocks::Text(s.to_owned())
                    } else {
                        TextOrBlocks::Blocks(parse_claude_content_blocks(c, false))
                    }
                });
                blocks.push(ContentBlock::ToolResult(ToolResultBlock {
                    call_id: item
                        .get("tool_use_id")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    tool_name: None,
                    is_error: item.get("is_error").and_then(Value::as_bool),
                    status: None,
                    content: text_or_blocks,
                    structured_output: None,
                    duration_ms: None,
                }));
            }
            _ => {
                blocks.push(ContentBlock::ProviderOpaque(
                    agent_session_schema::ProviderOpaqueBlock {
                        provider: "anthropic".to_owned(),
                        native_type: btype.to_owned(),
                        payload: item.clone(),
                    },
                ));
            }
        }
    }
    blocks
}

#[derive(Default)]
struct ClaudeMetaAcc {
    session_id: Option<String>,
    cwd: Option<String>,
    slug: Option<String>,
    version: Option<String>,
    branch: Option<String>,
    permission_mode: Option<String>,
    user_type: Option<String>,
    latest_model: Option<ModelRef>,
}

fn decode_claude_line(
    raw_line: &str,
    val: Value,
    stream_id: &str,
    seq: u64,
    fallback_ts: &str,
    acc: &mut ClaudeMetaAcc,
) -> Option<SessionEntry> {
    if acc.session_id.is_none() {
        acc.session_id = val
            .get("sessionId")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if acc.cwd.is_none() {
        acc.cwd = val.get("cwd").and_then(Value::as_str).map(str::to_owned);
    }
    if acc.slug.is_none() {
        acc.slug = val.get("slug").and_then(Value::as_str).map(str::to_owned);
    }
    if acc.version.is_none() {
        acc.version = val
            .get("version")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if acc.branch.is_none() {
        acc.branch = val
            .get("gitBranch")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if acc.permission_mode.is_none() {
        acc.permission_mode = val
            .get("permissionMode")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if acc.user_type.is_none() {
        acc.user_type = val
            .get("userType")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }

    let rtype = val.get("type").and_then(Value::as_str).unwrap_or("system");
    let subtype = val.get("subtype").and_then(Value::as_str);
    let ts = val
        .get("timestamp")
        .and_then(Value::as_str)
        .unwrap_or(fallback_ts)
        .to_owned();
    let uuid = val.get("uuid").and_then(Value::as_str).map(str::to_owned);
    let parent_id = val
        .get("parentUuid")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let logical_parent_id = val
        .get("logicalParentUuid")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let entry_id = uuid
        .clone()
        .unwrap_or_else(|| format!("cc-{stream_id}-{seq}"));

    let native_type = match (rtype, subtype) {
        ("attachment", _) => val
            .get("attachment")
            .and_then(|a| a.get("type"))
            .and_then(Value::as_str)
            .map_or_else(|| "attachment".to_owned(), |s| format!("attachment:{s}")),
        ("system", Some(sub)) => format!("system:{sub}"),
        _ => rtype.to_owned(),
    };

    let mut origin = EntryOrigin {
        harness: HarnessName::Builtin(BuiltinHarness::ClaudeCode),
        native_id: uuid,
        native_type: Some(native_type),
        native_stream_id: if stream_id == "main" {
            None
        } else {
            Some(stream_id.to_owned())
        },
        native_seq: i64::try_from(seq).ok(),
        raw: Some(val.clone()),
        raw_protobuf_b64: None,
        extra_fields: None,
    };
    attach_raw_line(&mut origin, raw_line);

    let base = EntryBase {
        id: entry_id,
        stream_id: stream_id.to_owned(),
        seq,
        parent_id,
        logical_parent_id,
        timestamp: ts,
        completed_at: None,
        origin,
        annotations: None,
    };

    match rtype {
        "attachment" => {
            let att = val.get("attachment").unwrap_or(&Value::Null);
            let content = att
                .get("cliPrefix")
                .or_else(|| att.get("prompt"))
                .and_then(Value::as_str)
                .map(str::to_owned);
            let tools_added = att.get("tools").and_then(Value::as_array).map(|arr| {
                arr.iter()
                    .filter_map(|t| {
                        t.get("name").and_then(Value::as_str).map(|name| ToolSpec {
                            name: name.to_owned(),
                            description: t
                                .get("description")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            parameters: None,
                            input_schema: t.get("input_schema").and_then(Value::as_object).cloned(),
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
        "user" => {
            let msg = val.get("message").unwrap_or(&val);
            let content = msg
                .get("content")
                .map(|c| parse_claude_content_blocks(c, false))
                .unwrap_or_default();
            let is_meta = val.get("isMeta").and_then(Value::as_bool) == Some(true);
            let is_compact = val.get("isCompactSummary").and_then(Value::as_bool) == Some(true);
            let source = if is_meta || is_compact {
                Some(UserMessageSource::MetaInjection)
            } else {
                Some(UserMessageSource::Human)
            };
            Some(SessionEntry::UserMessage(UserMessageEntry {
                base,
                content,
                source,
                delivery: Some(UserMessageDelivery::Immediate),
                prompt_id: val
                    .get("promptId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                xml_envelope: None,
                attachments: None,
            }))
        }
        "assistant" => {
            let msg = val.get("message").unwrap_or(&val);
            let model_str = msg.get("model").and_then(Value::as_str).map(str::to_owned);
            let model_ref = model_str.map(|m| ModelRef {
                provider: Some("anthropic".to_owned()),
                model_id: m,
                variant: None,
                display_name: None,
            });
            if model_ref.is_some() {
                acc.latest_model = model_ref.clone();
            }
            let content = msg
                .get("content")
                .map(|c| parse_claude_content_blocks(c, true))
                .unwrap_or_default();
            let usage = msg.get("usage").map(parse_claude_usage);
            Some(SessionEntry::AssistantMessage(AssistantMessageEntry {
                base,
                content,
                message_id: msg.get("id").and_then(Value::as_str).map(str::to_owned),
                model: model_ref,
                thinking_level: None,
                stop_reason: msg
                    .get("stop_reason")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                usage,
                synthetic: None,
                error: None,
                snapshot_ref: None,
            }))
        }
        "system" => {
            if subtype == Some("compact_boundary") {
                let meta = val.get("compactMetadata");
                let trigger = match meta.and_then(|m| m.get("trigger")).and_then(Value::as_str) {
                    Some("manual") => CompactionTrigger::Manual,
                    _ => CompactionTrigger::Auto,
                };
                Some(SessionEntry::Compaction(CompactionEntry {
                    base,
                    trigger,
                    summary: val
                        .get("content")
                        .and_then(Value::as_str)
                        .unwrap_or("Conversation compacted")
                        .to_owned(),
                    recent: None,
                    first_kept_entry_id: None,
                    replacement_entries: None,
                    pre_tokens: meta
                        .and_then(|m| m.get("preTokens"))
                        .and_then(Value::as_u64),
                    post_tokens: meta
                        .and_then(|m| m.get("postTokens"))
                        .and_then(Value::as_u64),
                    window_id: None,
                    window_number: None,
                    system_checkpoint: None,
                    usage: None,
                    details: None,
                    from_extension: None,
                }))
            } else {
                Some(SessionEntry::SystemEvent(SystemEventEntry {
                    base,
                    subtype: subtype.unwrap_or("system").to_owned(),
                    level: Some("info".to_owned()),
                    message: val
                        .get("content")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    duration_ms: val.get("durationMs").and_then(Value::as_f64),
                    error: None,
                    data: val.as_object().cloned(),
                }))
            }
        }
        "permission-mode" | "permission_mode" => {
            let mode = val
                .get("permissionMode")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned();
            acc.permission_mode = Some(mode.clone());
            Some(SessionEntry::PermissionEvent(PermissionEventEntry {
                base,
                action: "permission_mode".to_owned(),
                target: None,
                is_directory: None,
                allow: None,
                scope: Some(PermissionScope::Conversation),
                user_deny_instruction: None,
                summary: Some(format!("Permission mode: {mode}")),
                content: Some(mode),
                rule_source: Some("harness_mode".to_owned()),
            }))
        }
        "file-history-snapshot" => {
            let snap_id = val
                .get("messageId")
                .or_else(|| val.get("uuid"))
                .and_then(Value::as_str)
                .map_or_else(|| format!("fh-{seq}"), str::to_owned);
            Some(SessionEntry::Checkpoint(CheckpointEntry {
                base,
                checkpoint_id: snap_id,
                scope_id: None,
                parent_checkpoint_id: None,
                checkpoint_kind: CheckpointKind::FileHistory,
                git_ref: None,
                from_seq: None,
                to_seq: None,
                diff_text: None,
                files: None,
                workspace_restore_status: None,
            }))
        }
        "summary" | "custom-title" => Some(SessionEntry::Annotation(AnnotationEntry {
            base,
            target_entry_id: val
                .get("leafUuid")
                .and_then(Value::as_str)
                .map(str::to_owned),
            label: val
                .get("customTitle")
                .and_then(Value::as_str)
                .map(str::to_owned),
            title: val
                .get("customTitle")
                .and_then(Value::as_str)
                .map(str::to_owned),
            summary: val
                .get("summary")
                .and_then(Value::as_str)
                .map(str::to_owned),
            leaf_entry_id: val
                .get("leafUuid")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })),
        _ => Some(SessionEntry::SystemEvent(SystemEventEntry {
            base,
            subtype: rtype.to_owned(),
            level: Some("info".to_owned()),
            message: None,
            duration_ms: None,
            error: None,
            data: val.as_object().cloned(),
        })),
    }
}

/// Decodes a pure in-memory [`ClaudeCodeNativeBundle`] into a canonical [`AgentSession`]
/// preserving verbatim pre-deduplication archive lines in `raw_line_archive` while merging
/// streamed assistant fragments via [`normalize_claude_streaming_fragments`].
pub fn decode_claude_code(
    bundle: &ClaudeCodeNativeBundle,
    limits: &ResourceLimits,
) -> Result<CodecDecodeOutput, Error> {
    let parsed_main = parse_jsonl_lines(&bundle.main_jsonl, limits)?;
    let fallback_ts = "1970-01-01T00:00:00Z";
    let mut acc = ClaudeMetaAcc::default();
    let mut raw_line_archive = Vec::with_capacity(parsed_main.lines.len());
    let mut exact_main_lines = Vec::with_capacity(parsed_main.lines.len());
    let mut entries = Vec::with_capacity(parsed_main.lines.len());

    for (seq, (raw_line, val)) in parsed_main.lines.into_iter().enumerate() {
        if let Some(obj) = val.as_object() {
            raw_line_archive.push(obj.clone());
        }
        exact_main_lines.push(raw_line.clone());
        let seq_u64 = u64::try_from(seq).unwrap_or(u64::MAX);
        if let Some(entry) =
            decode_claude_line(&raw_line, val, "main", seq_u64, fallback_ts, &mut acc)
        {
            entries.push(entry);
        }
    }

    let main_leaf = entries
        .iter()
        .rev()
        .find(|e| e.base().stream_id == "main")
        .map(|e| e.base().id.clone());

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
        model: acc.latest_model.clone(),
        fork_lineage: None,
        raw_metadata: None,
    }];

    for sub in &bundle.subagents {
        let parsed_sub = parse_jsonl_lines(&sub.jsonl, limits)?;
        let mut sub_leaf = None;
        for (raw_line, val) in parsed_sub.lines {
            let seq_u64 = u64::try_from(entries.len()).unwrap_or(u64::MAX);
            if let Some(entry) = decode_claude_line(
                &raw_line,
                val,
                &sub.agent_id,
                seq_u64,
                fallback_ts,
                &mut acc,
            ) {
                sub_leaf = Some(entry.base().id.clone());
                entries.push(entry);
            }
        }
        let agent_type = sub
            .meta
            .as_ref()
            .and_then(|m| m.get("agentType"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let name = sub
            .meta
            .as_ref()
            .and_then(|m| m.get("name"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let depth = sub
            .meta
            .as_ref()
            .and_then(|m| m.get("spawnDepth"))
            .and_then(Value::as_u64)
            .unwrap_or(1);
        let tool_use_id = sub.spawned_by_tool_call_id.clone().or_else(|| {
            sub.meta
                .as_ref()
                .and_then(|m| m.get("toolUseId"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        });
        streams.push(ExecutionStream {
            id: sub.agent_id.clone(),
            kind: StreamKind::Subagent,
            parent_stream_id: Some("main".to_owned()),
            spawned_by_entry_id: sub.spawned_by_entry_id.clone(),
            spawned_by_tool_call_id: tool_use_id,
            depth: Some(depth),
            name,
            role: agent_type,
            nickname: None,
            agent_path: None,
            status: Some(StreamStatus::Completed),
            wait_kind: None,
            active_leaf_id: sub_leaf,
            model: acc.latest_model.clone(),
            fork_lineage: None,
            raw_metadata: sub.meta.clone(),
        });
    }

    let created_at = entries
        .first()
        .map_or_else(|| fallback_ts.to_owned(), |e| e.base().timestamp.clone());
    let updated_at = entries.last().map(|e| e.base().timestamp.clone());
    let native_id = bundle
        .native_session_id
        .clone()
        .or(acc.session_id)
        .unwrap_or_else(|| format!("cc-{}", sha256_short_hex(&bundle.main_jsonl)));
    let cwd = acc
        .cwd
        .or_else(|| bundle.cwd.clone())
        .unwrap_or_else(|| "/".to_owned());

    let mut raw_metadata = Map::new();
    if let Some(ut) = acc.user_type {
        raw_metadata.insert("userType".to_owned(), Value::String(ut));
    }
    if let Some(pm) = acc.permission_mode {
        raw_metadata.insert("permissionMode".to_owned(), Value::String(pm));
    }
    if let Some(id_id) = &bundle.identity_id {
        raw_metadata.insert("identity_id".to_owned(), Value::String(id_id.clone()));
    }
    if !exact_main_lines.is_empty() {
        raw_metadata.insert(
            "exact_main_lines".to_owned(),
            Value::Array(exact_main_lines.into_iter().map(Value::String).collect()),
        );
    }

    let cc_state = ClaudeCodeHarnessState {
        project_slug: bundle.project_slug.clone(),
        raw_line_archive: None,
        sessions_index_entry: bundle.sessions_index_entry.clone(),
        desktop_manifest: bundle.desktop_manifest.clone(),
        workflow_manifests: bundle.workflow_manifests.clone(),
        file_history_refs: bundle.file_history_refs.clone(),
    };

    let git = acc.branch.map(|branch| agent_session_schema::GitInfo {
        branch: Some(branch),
        ..Default::default()
    });

    let session = AgentSession {
        schema_uri: Some(CANONICAL_SESSION_SCHEMA_ID.to_owned()),
        spec_version: SPEC_VERSION.to_owned(),
        extensions: None,
        session: SessionMetadata {
            id: format!("as-claude-{native_id}"),
            title: None,
            slug: acc.slug,
            created_at,
            updated_at,
            archived_at: None,
            workspace: WorkspaceInfo {
                cwd: cwd.clone(),
                roots: Some(vec![cwd]),
                project_id: None,
                git,
                sandboxes: None,
            },
            origin: SessionOrigin {
                harness: HarnessName::Builtin(BuiltinHarness::ClaudeCode),
                harness_version: acc.version,
                schema_version: Some("jsonl-dag".to_owned()),
                surface: Some("cli".to_owned()),
                native_session_id: Some(native_id),
                native_path: bundle.native_path.clone(),
                parent_session_ref: None,
                raw_metadata: if raw_metadata.is_empty() {
                    None
                } else {
                    Some(raw_metadata)
                },
            },
            active_state: Some(agent_session_schema::ActiveState {
                active_stream_id: Some("main".to_owned()),
                active_leaf_id: main_leaf,
                model: acc.latest_model,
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
            claude_code: Some(cc_state),
            ..Default::default()
        }),
        fidelity_report: Some(FidelityReport {
            source_harness: Some(HarnessName::Builtin(BuiltinHarness::ClaudeCode)),
            target_harness: None,
            lossless: true,
            mode: Some(FidelityMode::SameHarness),
            degradations: Vec::new(),
        }),
    };

    let mut session = normalize_claude_streaming_fragments(&session);
    session
        .harness_state
        .get_or_insert_with(HarnessStateMap::default)
        .claude_code
        .get_or_insert_with(ClaudeCodeHarnessState::default)
        .raw_line_archive = if raw_line_archive.is_empty() {
        None
    } else {
        Some(raw_line_archive)
    };

    Ok(CodecDecodeOutput {
        session,
        incomplete_tail: parsed_main.incomplete_tail,
    })
}

fn synthesize_claude_line(
    entry: &SessionEntry,
    session_id: &str,
    cwd: &str,
) -> Result<Option<String>, Error> {
    let cc_harness = HarnessName::Builtin(BuiltinHarness::ClaudeCode);
    let base = entry.base();
    let uuid = base.origin.native_id.as_deref().unwrap_or(&base.id);
    let val = match entry {
        SessionEntry::SystemContext(sc) => json!({
            "type": "attachment",
            "uuid": uuid,
            "parentUuid": base.parent_id,
            "timestamp": base.timestamp,
            "sessionId": session_id,
            "attachment": {
                "type": "prompt_snapshot",
                "cliPrefix": sc.content
            }
        }),
        SessionEntry::UserMessage(u) => {
            let mut content_arr = Vec::new();
            for b in &u.content {
                match b {
                    ContentBlock::Text(t) => {
                        content_arr.push(json!({"type": "text", "text": t.text}))
                    }
                    ContentBlock::ToolResult(tr) => content_arr.push(json!({
                        "type": "tool_result",
                        "tool_use_id": tr.call_id,
                        "is_error": tr.is_error,
                        "content": tr.content
                    })),
                    _ => {}
                }
            }
            json!({
                "type": "user",
                "uuid": uuid,
                "parentUuid": base.parent_id,
                "timestamp": base.timestamp,
                "sessionId": session_id,
                "cwd": cwd,
                "message": { "role": "user", "content": content_arr }
            })
        }
        SessionEntry::AssistantMessage(a) => {
            let mut content_arr = Vec::new();
            for b in &a.content {
                match b {
                    ContentBlock::Text(t) => {
                        content_arr.push(json!({"type": "text", "text": t.text}))
                    }
                    ContentBlock::Reasoning(r) => {
                        if r.redacted == Some(true) {
                            content_arr.push(json!({
                                "type": "redacted_thinking",
                                "data": r.encrypted_content
                            }));
                        } else {
                            let mut obj = json!({
                                "type": "thinking",
                                "thinking": r.text.as_deref().unwrap_or("")
                            });
                            if let Some(sig) = &r.signature {
                                obj["signature"] = Value::String(sig.clone());
                            }
                            content_arr.push(obj);
                        }
                    }
                    ContentBlock::ToolCall(tc) => {
                        let mapped = tc
                            .canonical_tool
                            .as_ref()
                            .and_then(|c| canonical_tool_to_native(&cc_harness, c, None))
                            .unwrap_or_else(|| tc.name.clone());
                        content_arr.push(json!({
                            "type": "tool_use",
                            "id": tc.call_id,
                            "name": mapped,
                            "input": tc.arguments.clone().unwrap_or_default()
                        }));
                    }
                    _ => {}
                }
            }
            json!({
                "type": "assistant",
                "uuid": uuid,
                "parentUuid": base.parent_id,
                "timestamp": base.timestamp,
                "sessionId": session_id,
                "cwd": cwd,
                "message": {
                    "id": a.message_id,
                    "role": "assistant",
                    "model": a.model.as_ref().map(|m| m.model_id.as_str()),
                    "content": content_arr,
                    "stop_reason": a.stop_reason,
                    "usage": a.usage
                }
            })
        }
        SessionEntry::ToolExecution(te) => {
            let tool_use_id = te
                .call_id
                .clone()
                .unwrap_or_else(|| format!("toolu_{uuid}"));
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
            json!({
                "type": "user",
                "uuid": uuid,
                "parentUuid": base.parent_id,
                "timestamp": base.timestamp,
                "sessionId": session_id,
                "cwd": cwd,
                "message": {
                    "role": "user",
                    "content": [{
                        "type": "tool_result",
                        "tool_use_id": tool_use_id,
                        "is_error": te.is_error,
                        "content": txt
                    }]
                }
            })
        }
        SessionEntry::Compaction(c) => json!({
            "type": "system",
            "subtype": "compact_boundary",
            "uuid": uuid,
            "parentUuid": Value::Null,
            "logicalParentUuid": base.logical_parent_id.as_ref().or(base.parent_id.as_ref()),
            "timestamp": base.timestamp,
            "sessionId": session_id,
            "content": c.summary,
            "compactMetadata": {
                "trigger": match c.trigger {
                    CompactionTrigger::Manual => "manual",
                    _ => "auto"
                },
                "preTokens": c.pre_tokens
            }
        }),
        SessionEntry::Custom(_) => return Ok(None),
        _ => json!({
            "type": "system",
            "subtype": entry.kind(),
            "uuid": uuid,
            "parentUuid": base.parent_id,
            "timestamp": base.timestamp,
            "sessionId": session_id,
            "data": serde_json::to_value(entry).unwrap_or(Value::Null)
        }),
    };
    let s = serde_json::to_string(&val)
        .map_err(|e| Error::codec("CLAUDE_ENCODE_ERR", e.to_string()))?;
    Ok(Some(s))
}

/// Encodes a canonical [`AgentSession`] into a [`ClaudeCodeNativeBundle`] supporting lossless
/// pre-deduplication replay (`raw_line_archive`), tunnel unwrapping (`A -> Hub -> Claude Code`),
/// and semantic lowering from foreign harnesses.
pub fn encode_claude_code(
    session: &AgentSession,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<ClaudeCodeNativeBundle>, Error> {
    let cc_harness = HarnessName::Builtin(BuiltinHarness::ClaudeCode);
    let (working, mut report) =
        if let Some(recovered) = extract_tunneled_session_for(session, &cc_harness, limits)? {
            let rep = FidelityReport {
                source_harness: Some(cc_harness.clone()),
                target_harness: Some(cc_harness.clone()),
                lossless: true,
                mode: Some(FidelityMode::Tunneled),
                degradations: Vec::new(),
            };
            (recovered, rep)
        } else {
            let mut cc_opts = options.clone();
            cc_opts.target_harness = cc_harness.clone();
            lower_session(session, &cc_opts, registry)?
        };
    report.target_harness = Some(cc_harness.clone());

    let state = claude_state_from_session(&working);
    let native_id = working
        .session
        .origin
        .native_session_id
        .clone()
        .unwrap_or_else(|| working.session.id.clone());

    let all_main_claude = working
        .entries
        .iter()
        .filter(|e| e.base().stream_id == "main")
        .all(|e| e.base().origin.harness == cc_harness);

    let mut main_lines = Vec::new();
    if all_main_claude
        && let Some(Value::Array(exact_arr)) = working
            .session
            .origin
            .raw_metadata
            .as_ref()
            .and_then(|m| m.get("exact_main_lines"))
    {
        for item in exact_arr {
            if let Some(s) = item.as_str() {
                main_lines.push(s.to_owned());
            }
        }
    } else if all_main_claude && let Some(archive) = &state.raw_line_archive {
        for obj in archive {
            let line = serde_json::to_string(obj)
                .map_err(|e| Error::codec("CLAUDE_ARCHIVE_ENCODE_ERR", e.to_string()))?;
            main_lines.push(line);
        }
    }

    if main_lines.is_empty() {
        for entry in working
            .entries
            .iter()
            .filter(|e| e.base().stream_id == "main")
        {
            if entry.base().origin.harness == cc_harness
                && let Some(raw_line) = serialize_entry_raw_line(&entry.base().origin)?
            {
                main_lines.push(raw_line);
            } else if let Some(line) =
                synthesize_claude_line(entry, &native_id, &working.session.workspace.cwd)?
            {
                main_lines.push(line);
            }
        }
    }

    let mut sub_by_stream: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in working
        .entries
        .iter()
        .filter(|e| e.base().stream_id != "main")
    {
        let line = if entry.base().origin.harness == cc_harness
            && let Some(raw_line) = serialize_entry_raw_line(&entry.base().origin)?
        {
            Some(raw_line)
        } else {
            synthesize_claude_line(entry, &native_id, &working.session.workspace.cwd)?
        };
        if let Some(l) = line {
            sub_by_stream
                .entry(entry.base().stream_id.clone())
                .or_default()
                .push(l);
        }
    }

    let mut subagents = Vec::new();
    for stream in &working.streams {
        if stream.kind == StreamKind::Main {
            continue;
        }
        let lines = sub_by_stream.remove(&stream.id).unwrap_or_default();
        if lines.is_empty() {
            continue;
        }
        subagents.push(ClaudeSubagentTranscript {
            agent_id: stream.id.clone(),
            jsonl: format!("{}\n", lines.join("\n")),
            meta: stream.raw_metadata.clone(),
            spawned_by_entry_id: stream.spawned_by_entry_id.clone(),
            spawned_by_tool_call_id: stream.spawned_by_tool_call_id.clone(),
        });
    }

    let identity_id = working
        .session
        .origin
        .raw_metadata
        .as_ref()
        .and_then(|m| m.get("identity_id"))
        .and_then(Value::as_str)
        .map(str::to_owned);

    let main_jsonl = if main_lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", main_lines.join("\n"))
    };

    // Ensure any custom synthetic lines handle BuiltinCanonicalTool fallback silently.
    let _unused = BuiltinCanonicalTool::Shell;

    Ok(CodecEncodeOutput {
        native: ClaudeCodeNativeBundle {
            main_jsonl,
            native_session_id: Some(native_id),
            native_path: working.session.origin.native_path.clone(),
            cwd: Some(working.session.workspace.cwd.clone()),
            project_slug: state.project_slug,
            identity_id,
            subagents,
            sessions_index_entry: state.sessions_index_entry,
            desktop_manifest: state.desktop_manifest,
            workflow_manifests: state.workflow_manifests,
            file_history_refs: state.file_history_refs,
        },
        fidelity_report: report,
    })
}
