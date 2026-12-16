//! Sans-I/O Pi coding agent JSONL codec (`v1`/`v2`/`v3`, multi-root trees, `context_edit`,
//! and non-context `agent-session.envelope.v1` hub tunneling via `custom` entries).

use crate::tools::{builtin_native_to_canonical, canonical_tool_to_native};
use crate::types::{
    CodecDecodeOutput, CodecEncodeOutput, PiNativeBundle, attach_raw_line,
    extract_tunneled_session_for, parse_jsonl_lines, pi_state_from_session,
    serialize_entry_raw_line, sha256_short_hex,
};
use agent_session_core::{LowerOptions, lower_session};
use agent_session_schema::{
    AgentSession, AnnotationEntry, AssistantMessageEntry, BranchSummaryEntry, BuiltinHarness,
    CANONICAL_SESSION_SCHEMA_ID, CanonicalToolName, CompactionEntry, CompactionTrigger,
    ContentBlock, ContextEditEntry, ContextEditOperation, CostBreakdown, CustomData, CustomEntry,
    EntryBase, EntryOrigin, Error, ExecutionStream, ExtensionRegistry, FidelityMode,
    FidelityReport, HarnessName, HarnessStateMap, ModelChangeEntry, ModelRef, PiHarnessState,
    ReasoningBlock, ResourceLimits, SPEC_VERSION, SessionEntry, SessionMetadata, SessionOrigin,
    StreamKind, StreamStatus, SystemContextEntry, SystemContextMode, SystemEventEntry,
    TUNNEL_ENVELOPE_CUSTOM_TYPE, TextBlock, TextOrBlocks, TokenUsage, ToolCallBlock, ToolSpec,
    TunnelEnvelope, UsageEventEntry, UserMessageDelivery, UserMessageEntry, UserMessageSource,
    WorkspaceInfo,
};
use serde_json::{Map, Value, json};

fn parse_pi_usage(obj: &Value) -> TokenUsage {
    let cost = obj.get("cost");
    let total_cost = cost.and_then(|c| c.get("total")).and_then(Value::as_f64);
    TokenUsage {
        input_tokens: obj
            .get("input")
            .or_else(|| obj.get("inputTokens"))
            .and_then(Value::as_u64),
        output_tokens: obj
            .get("output")
            .or_else(|| obj.get("outputTokens"))
            .and_then(Value::as_u64),
        reasoning_tokens: obj.get("reasoningTokens").and_then(Value::as_u64),
        cache_read_tokens: obj
            .get("cacheRead")
            .or_else(|| obj.get("cacheReadTokens"))
            .and_then(Value::as_u64),
        cache_write_tokens: obj
            .get("cacheWrite")
            .or_else(|| obj.get("cacheWriteTokens"))
            .and_then(Value::as_u64),
        cached_input_tokens: None,
        total_tokens: obj
            .get("totalTokens")
            .or_else(|| obj.get("total"))
            .and_then(Value::as_u64),
        cost_usd: total_cost,
        cost_breakdown: cost.map(|c| CostBreakdown {
            input_usd: c.get("input").and_then(Value::as_f64),
            output_usd: c.get("output").and_then(Value::as_f64),
            reasoning_usd: None,
            cache_read_usd: c.get("cacheRead").and_then(Value::as_f64),
            cache_write_usd: c.get("cacheWrite").and_then(Value::as_f64),
            total_usd: total_cost,
        }),
    }
}

fn parse_pi_blocks(val: &Value) -> Vec<ContentBlock> {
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
            "thinking" | "reasoning" => {
                blocks.push(ContentBlock::Reasoning(ReasoningBlock {
                    text: item
                        .get("thinking")
                        .or_else(|| item.get("text"))
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    redacted: item.get("redacted").and_then(Value::as_bool),
                    signature: item
                        .get("signature")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    encrypted_content: None,
                    provider_metadata: None,
                    raw_thinking: None,
                }));
            }
            "toolCall" | "tool_call" => {
                let name = item
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or("bash")
                    .to_owned();
                let canonical = builtin_native_to_canonical(BuiltinHarness::Pi, &name)
                    .map(CanonicalToolName::Builtin);
                blocks.push(ContentBlock::ToolCall(ToolCallBlock {
                    call_id: item.get("id").and_then(Value::as_str).map(str::to_owned),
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
                blocks.push(ContentBlock::ProviderOpaque(
                    agent_session_schema::ProviderOpaqueBlock {
                        provider: "pi".to_owned(),
                        native_type: btype.to_owned(),
                        payload: item.clone(),
                    },
                ));
            }
        }
    }
    blocks
}

/// Decodes a pure in-memory [`PiNativeBundle`] (`v1`/`v2`/`v3`) into a canonical
/// [`AgentSession`], tracking multi-root forest roots in `PiHarnessState` and unpacking any
/// embedded `agent-session.envelope.v1` `TunnelEnvelope`.
pub fn decode_pi(
    bundle: &PiNativeBundle,
    limits: &ResourceLimits,
) -> Result<CodecDecodeOutput, Error> {
    let parsed = parse_jsonl_lines(&bundle.main_jsonl, limits)?;
    let fallback_ts = "1970-01-01T00:00:00Z";

    let mut header_version: Option<u8> = Some(3);
    let mut header_raw_line: Option<String> = None;
    let mut native_session_id = bundle.native_session_id.clone();
    let mut cwd = bundle.cwd.clone();
    let mut parent_session: Option<String> = None;
    let mut created_at: Option<String> = None;
    let mut root_entry_ids = Vec::new();
    let mut tunnel_custom_type: Option<String> = None;
    let mut latest_model: Option<ModelRef> = None;
    let mut title: Option<String> = None;
    let mut entries = Vec::new();

    for (raw_line, val) in parsed.lines {
        let rtype = val.get("type").and_then(Value::as_str).unwrap_or("");
        if rtype == "session" {
            header_raw_line = Some(raw_line);
            header_version = val
                .get("version")
                .and_then(Value::as_u64)
                .and_then(|v| u8::try_from(v).ok())
                .filter(|v| (1..=3).contains(v))
                .or(Some(3));
            if native_session_id.is_none() {
                native_session_id = val.get("id").and_then(Value::as_str).map(str::to_owned);
            }
            if cwd.is_none() {
                cwd = val.get("cwd").and_then(Value::as_str).map(str::to_owned);
            }
            parent_session = val
                .get("parentSession")
                .and_then(Value::as_str)
                .map(str::to_owned);
            created_at = val
                .get("timestamp")
                .and_then(Value::as_str)
                .map(str::to_owned);
            continue;
        }

        let seq_u64 = u64::try_from(entries.len()).unwrap_or(u64::MAX);
        let ts = val
            .get("timestamp")
            .and_then(Value::as_str)
            .unwrap_or(fallback_ts)
            .to_owned();
        let entry_id = val
            .get("id")
            .and_then(Value::as_str)
            .map_or_else(|| format!("pi-{seq_u64}"), str::to_owned);
        let parent_id = val
            .get("parentId")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if parent_id.is_none() {
            root_entry_ids.push(entry_id.clone());
        }

        let role = val
            .get("message")
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str);
        let native_type = if rtype == "message" {
            format!("message:{}", role.unwrap_or("user"))
        } else {
            rtype.to_owned()
        };

        let mut origin = EntryOrigin {
            harness: HarnessName::Builtin(BuiltinHarness::Pi),
            native_id: Some(entry_id.clone()),
            native_type: Some(native_type),
            native_stream_id: None,
            native_seq: i64::try_from(seq_u64).ok(),
            raw: Some(val.clone()),
            raw_protobuf_b64: None,
            extra_fields: None,
        };
        attach_raw_line(&mut origin, &raw_line);

        let base = EntryBase {
            id: entry_id,
            stream_id: "main".to_owned(),
            seq: seq_u64,
            parent_id,
            logical_parent_id: None,
            timestamp: ts,
            completed_at: None,
            origin,
            annotations: None,
        };

        let entry = match rtype {
            "message" => {
                let msg = val.get("message").unwrap_or(&val);
                match role.unwrap_or("user") {
                    "system" => {
                        let tools_added =
                            msg.get("toolsAdded").and_then(Value::as_array).map(|arr| {
                                arr.iter()
                                    .filter_map(|t| {
                                        t.get("name").and_then(Value::as_str).map(|n| ToolSpec {
                                            name: n.to_owned(),
                                            description: t
                                                .get("description")
                                                .and_then(Value::as_str)
                                                .map(str::to_owned),
                                            parameters: t
                                                .get("parameters")
                                                .and_then(Value::as_object)
                                                .cloned(),
                                            input_schema: None,
                                            server_name: None,
                                        })
                                    })
                                    .collect()
                            });
                        SessionEntry::SystemContext(SystemContextEntry {
                            base,
                            mode: if msg.get("mode").and_then(Value::as_str) == Some("delta") {
                                SystemContextMode::Delta
                            } else {
                                SystemContextMode::Full
                            },
                            content: msg
                                .get("content")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            sections: msg.get("sections").and_then(Value::as_object).cloned(),
                            tools_added,
                            tools_removed: msg.get("toolsRemoved").and_then(Value::as_array).map(
                                |a| {
                                    a.iter()
                                        .filter_map(|v| v.as_str().map(str::to_owned))
                                        .collect()
                                },
                            ),
                            deferred_tools: None,
                            epoch_seq: None,
                        })
                    }
                    "assistant" => {
                        let mref = msg.get("model").and_then(Value::as_str).map(|id| ModelRef {
                            provider: msg
                                .get("provider")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            model_id: id.to_owned(),
                            variant: None,
                            display_name: None,
                        });
                        if mref.is_some() {
                            latest_model = mref.clone();
                        }
                        let content = msg.get("content").map(parse_pi_blocks).unwrap_or_default();
                        SessionEntry::AssistantMessage(AssistantMessageEntry {
                            base,
                            content,
                            message_id: msg.get("id").and_then(Value::as_str).map(str::to_owned),
                            model: mref,
                            thinking_level: msg
                                .get("thinkingLevel")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            stop_reason: msg
                                .get("stopReason")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                            usage: msg.get("usage").map(parse_pi_usage),
                            synthetic: None,
                            error: None,
                            snapshot_ref: None,
                        })
                    }
                    _ => {
                        let content = msg.get("content").map(parse_pi_blocks).unwrap_or_default();
                        SessionEntry::UserMessage(UserMessageEntry {
                            base,
                            content,
                            source: Some(UserMessageSource::Human),
                            delivery: Some(UserMessageDelivery::Immediate),
                            prompt_id: None,
                            xml_envelope: None,
                            attachments: None,
                        })
                    }
                }
            }
            "model_change" | "thinking_level_change" => {
                let model_id = val
                    .get("modelId")
                    .or_else(|| val.get("model"))
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                let mref = ModelRef {
                    provider: val
                        .get("provider")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    model_id,
                    variant: None,
                    display_name: None,
                };
                latest_model = Some(mref.clone());
                SessionEntry::ModelChange(ModelChangeEntry {
                    base,
                    model: mref,
                    previous_model: None,
                    thinking_level: val
                        .get("thinkingLevel")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    agent_name: None,
                })
            }
            "usage" => SessionEntry::UsageEvent(UsageEventEntry {
                base,
                usage_kind: "pi_usage".to_owned(),
                model: latest_model.clone(),
                usage: parse_pi_usage(val.get("usage").unwrap_or(&val)),
                cumulative_usage: None,
                note: None,
            }),
            "compaction" => SessionEntry::Compaction(CompactionEntry {
                base,
                trigger: CompactionTrigger::Manual,
                summary: val
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("Pi compaction")
                    .to_owned(),
                recent: None,
                first_kept_entry_id: val
                    .get("firstKeptEntryId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                replacement_entries: None,
                pre_tokens: val.get("tokensBefore").and_then(Value::as_u64),
                post_tokens: val.get("tokensAfter").and_then(Value::as_u64),
                window_id: None,
                window_number: None,
                system_checkpoint: None,
                usage: None,
                details: val.get("details").and_then(Value::as_object).cloned(),
                from_extension: val.get("fromExtension").and_then(Value::as_bool),
            }),
            "context_edit" => {
                let op = match val.get("operation").and_then(Value::as_str) {
                    Some("replace") => ContextEditOperation::Replace,
                    _ => ContextEditOperation::Omit,
                };
                SessionEntry::ContextEdit(ContextEditEntry {
                    base,
                    target_entry_id: val
                        .get("targetEntryId")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    operation: op,
                    replacement_content: val.get("replacementContent").and_then(|v| {
                        v.as_str()
                            .map(|s| TextOrBlocks::Text(s.to_owned()))
                            .or_else(|| Some(TextOrBlocks::Blocks(parse_pi_blocks(v))))
                    }),
                })
            }
            "branch_summary" => SessionEntry::BranchSummary(BranchSummaryEntry {
                base,
                from_entry_id: val.get("fromId").and_then(Value::as_str).map(str::to_owned),
                summary: val
                    .get("summary")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_owned(),
                usage: None,
                details: val.get("details").and_then(Value::as_object).cloned(),
                from_extension: val.get("fromExtension").and_then(Value::as_bool),
            }),
            "custom" | "custom_message" => {
                let ctype = val
                    .get("customType")
                    .and_then(Value::as_str)
                    .unwrap_or("x-pi.custom")
                    .to_owned();
                let participates = val
                    .get("participatesInContext")
                    .and_then(Value::as_bool)
                    .unwrap_or(rtype == "custom_message");
                let custom_data = if ctype == TUNNEL_ENVELOPE_CUSTOM_TYPE {
                    tunnel_custom_type = Some(ctype.clone());
                    val.get("data").and_then(|d| {
                        serde_json::from_value::<TunnelEnvelope>(d.clone())
                            .ok()
                            .map(|env| CustomData::Tunnel(Box::new(env)))
                            .or_else(|| Some(CustomData::Json(d.clone())))
                    })
                } else {
                    val.get("data").cloned().map(CustomData::Json)
                };
                SessionEntry::Custom(CustomEntry {
                    base,
                    custom_type: ctype,
                    participates_in_context: participates,
                    display: val.get("display").and_then(Value::as_bool),
                    content: val
                        .get("content")
                        .and_then(Value::as_str)
                        .map(|s| TextOrBlocks::Text(s.to_owned())),
                    data: custom_data,
                })
            }
            "label" | "session_info" => {
                let lbl_title = val
                    .get("name")
                    .or_else(|| val.get("title"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                if title.is_none() && rtype == "session_info" {
                    title = lbl_title.clone();
                }
                SessionEntry::Annotation(AnnotationEntry {
                    base,
                    target_entry_id: val
                        .get("targetId")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    label: val.get("label").and_then(Value::as_str).map(str::to_owned),
                    title: lbl_title,
                    summary: None,
                    leaf_entry_id: None,
                })
            }
            _ => SessionEntry::SystemEvent(SystemEventEntry {
                base,
                subtype: rtype.to_owned(),
                level: Some("info".to_owned()),
                message: None,
                duration_ms: None,
                error: None,
                data: val.as_object().cloned(),
            }),
        };
        entries.push(entry);
    }

    let created = created_at
        .or_else(|| entries.first().map(|e| e.base().timestamp.clone()))
        .unwrap_or_else(|| fallback_ts.to_owned());
    let updated = entries.last().map(|e| e.base().timestamp.clone());
    let active_leaf = entries.last().map(|e| e.base().id.clone());
    let native_id =
        native_session_id.unwrap_or_else(|| format!("pi-{}", sha256_short_hex(&bundle.main_jsonl)));
    let resolved_cwd = cwd.unwrap_or_else(|| "/".to_owned());

    let mut raw_meta = Map::new();
    if let Some(hline) = header_raw_line {
        raw_meta.insert("pi_header_raw".to_owned(), Value::String(hline));
    }

    let session = AgentSession {
        schema_uri: Some(CANONICAL_SESSION_SCHEMA_ID.to_owned()),
        spec_version: SPEC_VERSION.to_owned(),
        extensions: None,
        session: SessionMetadata {
            id: format!("as-pi-{native_id}"),
            title,
            slug: None,
            created_at: created,
            updated_at: updated,
            archived_at: None,
            workspace: WorkspaceInfo {
                cwd: resolved_cwd.clone(),
                roots: Some(vec![resolved_cwd]),
                project_id: None,
                git: None,
                sandboxes: None,
            },
            origin: SessionOrigin {
                harness: HarnessName::Builtin(BuiltinHarness::Pi),
                harness_version: None,
                schema_version: header_version.map(|v| v.to_string()),
                surface: Some("tui".to_owned()),
                native_session_id: Some(native_id),
                native_path: bundle.native_path.clone(),
                parent_session_ref: parent_session.clone(),
                raw_metadata: if raw_meta.is_empty() {
                    None
                } else {
                    Some(raw_meta)
                },
            },
            active_state: Some(agent_session_schema::ActiveState {
                active_stream_id: Some("main".to_owned()),
                active_leaf_id: active_leaf.clone(),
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
            active_leaf_id: active_leaf,
            model: latest_model,
            fork_lineage: None,
            raw_metadata: None,
        }],
        entries,
        artifacts: None,
        harness_state: Some(HarnessStateMap {
            pi: Some(PiHarnessState {
                header_version,
                parent_session,
                root_entry_ids: if root_entry_ids.is_empty() {
                    None
                } else {
                    Some(root_entry_ids)
                },
                tunnel_custom_type,
            }),
            ..Default::default()
        }),
        fidelity_report: Some(FidelityReport {
            source_harness: Some(HarnessName::Builtin(BuiltinHarness::Pi)),
            target_harness: None,
            lossless: true,
            mode: Some(FidelityMode::SameHarness),
            degradations: Vec::new(),
        }),
    };

    Ok(CodecDecodeOutput {
        session,
        incomplete_tail: parsed.incomplete_tail,
    })
}

fn synthesize_pi_line(entry: &SessionEntry) -> Result<String, Error> {
    let pi_harness = HarnessName::Builtin(BuiltinHarness::Pi);
    let base = entry.base();
    let val = match entry {
        SessionEntry::SystemContext(sc) => json!({
            "type": "message",
            "id": base.id,
            "parentId": base.parent_id,
            "timestamp": base.timestamp,
            "message": {
                "role": "system",
                "mode": match sc.mode {
                    SystemContextMode::Delta => "delta",
                    _ => "full"
                },
                "content": sc.content,
                "sections": sc.sections,
                "toolsAdded": sc.tools_added
            }
        }),
        SessionEntry::UserMessage(u) => {
            let content: Vec<Value> = u
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text(t) => Some(json!({"type": "text", "text": t.text})),
                    _ => None,
                })
                .collect();
            json!({
                "type": "message",
                "id": base.id,
                "parentId": base.parent_id,
                "timestamp": base.timestamp,
                "message": { "role": "user", "content": content }
            })
        }
        SessionEntry::AssistantMessage(a) => {
            let mut content = Vec::new();
            for b in &a.content {
                match b {
                    ContentBlock::Text(t) => content.push(json!({"type": "text", "text": t.text})),
                    ContentBlock::Reasoning(r) => content.push(json!({
                        "type": "thinking",
                        "thinking": r.text.as_deref().unwrap_or("")
                    })),
                    ContentBlock::ToolCall(tc) => {
                        let mapped = tc
                            .canonical_tool
                            .as_ref()
                            .and_then(|c| canonical_tool_to_native(&pi_harness, c, None))
                            .unwrap_or_else(|| tc.name.clone());
                        content.push(json!({
                            "type": "toolCall",
                            "id": tc.call_id,
                            "name": mapped,
                            "arguments": tc.arguments.clone().unwrap_or_default()
                        }));
                    }
                    _ => {}
                }
            }
            json!({
                "type": "message",
                "id": base.id,
                "parentId": base.parent_id,
                "timestamp": base.timestamp,
                "message": {
                    "role": "assistant",
                    "model": a.model.as_ref().map(|m| m.model_id.as_str()),
                    "provider": a.model.as_ref().and_then(|m| m.provider.as_deref()),
                    "content": content,
                    "stopReason": a.stop_reason
                }
            })
        }
        SessionEntry::ModelChange(m) => json!({
            "type": "model_change",
            "id": base.id,
            "parentId": base.parent_id,
            "timestamp": base.timestamp,
            "provider": m.model.provider,
            "modelId": m.model.model_id,
            "thinkingLevel": m.thinking_level
        }),
        SessionEntry::Compaction(c) => json!({
            "type": "compaction",
            "id": base.id,
            "parentId": base.parent_id,
            "timestamp": base.timestamp,
            "summary": c.summary,
            "firstKeptEntryId": c.first_kept_entry_id,
            "tokensBefore": c.pre_tokens
        }),
        SessionEntry::ContextEdit(ce) => json!({
            "type": "context_edit",
            "id": base.id,
            "parentId": base.parent_id,
            "timestamp": base.timestamp,
            "targetEntryId": ce.target_entry_id,
            "operation": match ce.operation {
                ContextEditOperation::Replace => "replace",
                _ => "omit"
            },
            "replacementContent": ce.replacement_content
        }),
        SessionEntry::BranchSummary(bs) => json!({
            "type": "branch_summary",
            "id": base.id,
            "parentId": base.parent_id,
            "timestamp": base.timestamp,
            "fromId": bs.from_entry_id,
            "summary": bs.summary
        }),
        SessionEntry::Custom(cu) => {
            let mut obj = json!({
                "type": "custom",
                "id": base.id,
                "parentId": base.parent_id,
                "timestamp": base.timestamp,
                "customType": cu.custom_type,
                "participatesInContext": cu.participates_in_context
            });
            if let Some(d) = cu.display {
                obj["display"] = Value::Bool(d);
            }
            if let Some(c) = &cu.content {
                obj["content"] = serde_json::to_value(c).unwrap_or(Value::Null);
            }
            if let Some(data) = &cu.data {
                obj["data"] = serde_json::to_value(data).unwrap_or(Value::Null);
            }
            obj
        }
        _ => json!({
            "type": entry.kind(),
            "id": base.id,
            "parentId": base.parent_id,
            "timestamp": base.timestamp,
            "data": serde_json::to_value(entry).unwrap_or(Value::Null)
        }),
    };
    serde_json::to_string(&val).map_err(|e| Error::codec("PI_ENCODE_ERR", e.to_string()))
}

/// Encodes a canonical [`AgentSession`] into a [`PiNativeBundle`], replaying exact lines on
/// same-harness round-trips and embedding `agent-session.envelope.v1` non-context `custom` lines
/// when tunneling foreign sessions through Pi.
pub fn encode_pi(
    session: &AgentSession,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<PiNativeBundle>, Error> {
    let pi_harness = HarnessName::Builtin(BuiltinHarness::Pi);
    let (working, mut report) =
        if let Some(recovered) = extract_tunneled_session_for(session, &pi_harness, limits)? {
            let rep = FidelityReport {
                source_harness: Some(pi_harness.clone()),
                target_harness: Some(pi_harness.clone()),
                lossless: true,
                mode: Some(FidelityMode::Tunneled),
                degradations: Vec::new(),
            };
            (recovered, rep)
        } else {
            let mut pi_opts = options.clone();
            pi_opts.target_harness = pi_harness.clone();
            lower_session(session, &pi_opts, registry)?
        };
    report.target_harness = Some(pi_harness.clone());

    let state = pi_state_from_session(&working);
    let header_ver = state.header_version.unwrap_or(3);
    let native_id = working
        .session
        .origin
        .native_session_id
        .clone()
        .unwrap_or_else(|| working.session.id.clone());

    let header_line = if working.session.origin.harness == pi_harness
        && let Some(Value::String(exact_hdr)) = working
            .session
            .origin
            .raw_metadata
            .as_ref()
            .and_then(|m| m.get("pi_header_raw"))
    {
        exact_hdr.clone()
    } else {
        let mut hdr = json!({
            "type": "session",
            "version": header_ver,
            "id": native_id,
            "timestamp": working.session.created_at,
            "cwd": working.session.workspace.cwd
        });
        if let Some(parent) = &state.parent_session {
            hdr["parentSession"] = Value::String(parent.clone());
        }
        serde_json::to_string(&hdr).map_err(|e| Error::codec("PI_HEADER_ERR", e.to_string()))?
    };

    let mut lines = vec![header_line];
    for entry in &working.entries {
        if entry.base().origin.harness == pi_harness
            && let Some(raw_line) = serialize_entry_raw_line(&entry.base().origin)?
        {
            lines.push(raw_line);
        } else {
            lines.push(synthesize_pi_line(entry)?);
        }
    }

    Ok(CodecEncodeOutput {
        native: PiNativeBundle {
            main_jsonl: format!("{}\n", lines.join("\n")),
            native_session_id: Some(native_id),
            native_path: working.session.origin.native_path.clone(),
            cwd: Some(working.session.workspace.cwd.clone()),
        },
        fidelity_report: report,
    })
}
