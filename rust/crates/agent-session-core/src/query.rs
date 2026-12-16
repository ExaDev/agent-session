//! Cross-harness transcript queries, permission extraction, and `trilean` entry filtering.

use crate::graph::traverse_active_branch;
use agent_session_schema::{
    AgentSession, CanonicalToolName, ContentBlock, Error, PermissionEventEntry, SessionEntry,
    ToolCallBlock, ToolResultBlock,
};
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};
use std::collections::BTreeMap;
use std::convert::Infallible;
use trilean_eval::evaluate::{Evaluation, Evaluator, Resolution, SyncResolvers};
use trilean_eval::schemas::read_predicate;
use trilean_eval::{ComputedValue, JsonValue};
use trilean_json_shape::{Shape, Value as ShapeValue};

/// Extracted tool invocation paired with its optional result along a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolCallSummary {
    /// Entry identifier emitting the tool call.
    pub entry_id: String,
    /// Optional correlation identifier.
    pub call_id: Option<String>,
    /// Native tool identifier.
    pub tool_name: String,
    /// Normalized canonical tool category if assigned.
    pub canonical_tool: Option<CanonicalToolName>,
    /// Tool invocation arguments object.
    pub arguments: Option<serde_json::Map<String, Value>>,
    /// True if execution errored (when outcome is available).
    pub is_error: Option<bool>,
    /// Status string if recorded (`completed`, `error`, `rejected`, etc.).
    pub status: Option<String>,
}

/// Summary outcome produced across [`query_transcript`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TranscriptQueryResult {
    /// Plain text of the latest user request on the active branch.
    pub user_request: Option<String>,
    /// Canonical entry ID of that latest user request.
    pub user_request_entry_id: Option<String>,
    /// Tool invocations executed in the latest user turn (since `user_request_entry_id`).
    pub tools_this_turn: Vec<ToolCallSummary>,
    /// Most recent tool call on the active branch (`None` if no tool invoked).
    pub latest_tool_call: Option<ToolCallSummary>,
    /// All tool outcomes observed along the active branch.
    pub tool_outcomes: Vec<ToolCallSummary>,
}

fn extract_blocks_text(blocks: &[ContentBlock]) -> Option<String> {
    let parts: Vec<&str> = blocks
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text(t) => Some(t.text.as_str()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("\n"))
    }
}

fn collect_tools_from_entry(
    entry: &SessionEntry,
    results_by_call_id: &BTreeMap<String, &ToolResultBlock>,
    out: &mut Vec<ToolCallSummary>,
) {
    match entry {
        SessionEntry::AssistantMessage(msg) => {
            for block in &msg.content {
                if let ContentBlock::ToolCall(ToolCallBlock {
                    call_id,
                    name,
                    canonical_tool,
                    arguments,
                    ..
                }) = block
                {
                    let matched_res = call_id
                        .as_deref()
                        .and_then(|cid| results_by_call_id.get(cid).copied());
                    out.push(ToolCallSummary {
                        entry_id: msg.base.id.clone(),
                        call_id: call_id.clone(),
                        tool_name: name.clone(),
                        canonical_tool: canonical_tool.clone(),
                        arguments: arguments.clone(),
                        is_error: matched_res.and_then(|r| r.is_error),
                        status: matched_res.and_then(|r| r.status.clone()),
                    });
                }
            }
        }
        SessionEntry::ToolExecution(te) => {
            out.push(ToolCallSummary {
                entry_id: te.base.id.clone(),
                call_id: te.call_id.clone(),
                tool_name: te.tool_name.clone(),
                canonical_tool: te.canonical_tool.clone(),
                arguments: te.arguments.clone(),
                is_error: te.is_error,
                status: Some(
                    serde_json::to_value(te.status)
                        .ok()
                        .and_then(|v| v.as_str().map(str::to_owned))
                        .unwrap_or_else(|| "unknown".to_owned()),
                ),
            });
        }
        _ => {}
    }
}

/// Computes normalized cross-harness transcript queries (`userRequest`, `toolsThisTurn`,
/// `latestToolCall`, `toolOutcomes`) replacing single-harness parsers such as legacy Claude JSONL readers.
pub fn query_transcript(
    session: &AgentSession,
    stream_id: Option<&str>,
) -> Result<TranscriptQueryResult, Error> {
    let view = traverse_active_branch(session, stream_id, true, false)?;

    let mut results_by_call_id: BTreeMap<String, &ToolResultBlock> = BTreeMap::new();
    for entry in &view.entries {
        if let SessionEntry::UserMessage(u) = entry {
            for block in &u.content {
                if let ContentBlock::ToolResult(tr) = block
                    && let Some(cid) = &tr.call_id
                {
                    results_by_call_id.insert(cid.clone(), tr);
                }
            }
        } else if let SessionEntry::AssistantMessage(a) = entry {
            for block in &a.content {
                if let ContentBlock::ToolResult(tr) = block
                    && let Some(cid) = &tr.call_id
                {
                    results_by_call_id.insert(cid.clone(), tr);
                }
            }
        }
    }

    let mut latest_user_idx: Option<usize> = None;
    let mut user_request: Option<String> = None;
    let mut user_request_entry_id: Option<String> = None;

    for (idx, entry) in view.entries.iter().enumerate() {
        if let SessionEntry::UserMessage(u) = entry
            && let Some(txt) = extract_blocks_text(&u.content)
        {
            latest_user_idx = Some(idx);
            user_request = Some(txt);
            user_request_entry_id = Some(u.base.id.clone());
        }
    }

    let mut tool_outcomes = Vec::new();
    let mut tools_this_turn = Vec::new();
    for (idx, entry) in view.entries.iter().enumerate() {
        let mut entry_tools = Vec::new();
        collect_tools_from_entry(entry, &results_by_call_id, &mut entry_tools);
        if latest_user_idx.is_some_and(|u_idx| idx >= u_idx) {
            tools_this_turn.extend(entry_tools.clone());
        }
        tool_outcomes.extend(entry_tools);
    }

    let latest_tool_call = tool_outcomes.last().cloned();

    Ok(TranscriptQueryResult {
        user_request,
        user_request_entry_id,
        tools_this_turn,
        latest_tool_call,
        tool_outcomes,
    })
}

/// Extracts all [`PermissionEventEntry`] records across the session in sequence order.
#[must_use]
pub fn extract_permission_events(session: &AgentSession) -> Vec<PermissionEventEntry> {
    session
        .entries
        .iter()
        .filter_map(|e| match e {
            SessionEntry::PermissionEvent(pe) => Some(pe.clone()),
            _ => None,
        })
        .collect()
}

fn serde_value_to_shape(val: &Value) -> Result<ShapeValue, Error> {
    match val {
        Value::Null => Ok(ShapeValue::Null),
        Value::Bool(b) => Ok(ShapeValue::Bool(*b)),
        Value::Number(n) => {
            let f = n.as_f64().filter(|x| x.is_finite()).ok_or_else(|| {
                Error::validation("NON_FINITE_NUMBER", format!("non-finite JSON number '{n}'"))
            })?;
            Ok(ShapeValue::Number(f))
        }
        Value::String(s) => Ok(ShapeValue::String(s.clone())),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(serde_value_to_shape(item)?);
            }
            Ok(ShapeValue::Array(out))
        }
        Value::Object(map) => {
            let mut pairs = Vec::with_capacity(map.len());
            for (k, v) in map {
                pairs.push((k.clone(), serde_value_to_shape(v)?));
            }
            Ok(ShapeValue::Object(pairs))
        }
    }
}

fn shape_value_to_computed(value: &ShapeValue) -> Result<Option<ComputedValue>, String> {
    match value {
        ShapeValue::Null => Ok(None),
        ShapeValue::Bool(flag) => Ok(Some(ComputedValue::Boolean { value: *flag })),
        ShapeValue::Number(number) => {
            if !number.is_finite() {
                return Err("non-finite number".to_owned());
            }
            Ok(Some(ComputedValue::Number {
                value: *number,
                unit: None,
            }))
        }
        ShapeValue::String(text) => Ok(Some(ComputedValue::Text {
            value: text.clone(),
        })),
        ShapeValue::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                match shape_value_to_computed(item)? {
                    Some(converted) => out.push(converted),
                    None => {
                        return Err(
                            "list elements passed in JSON context cannot be null".to_owned()
                        );
                    }
                }
            }
            Ok(Some(ComputedValue::List { items: out }))
        }
        ShapeValue::Object(pairs) => {
            if pairs.iter().any(|(key, _)| key == "kind") {
                ComputedValue::from_json(value)
                    .map(Some)
                    .map_err(|issues| issues.to_string())
            } else {
                Err("object without ComputedValue kind".to_owned())
            }
        }
    }
}

fn lookup_shape_path<'v>(context: &'v ShapeValue, path: &str) -> Option<&'v ShapeValue> {
    let mut current = context;
    for segment in path.split('.') {
        let ShapeValue::Object(entries) = current else {
            return None;
        };
        let (_, next) = entries.iter().find(|(key, _)| key == segment)?;
        current = next;
    }
    Some(current)
}

struct EntryShapeResolvers;

impl SyncResolvers<ShapeValue> for EntryShapeResolvers {
    type Error = Infallible;

    fn resolve_value(
        &self,
        key: &JsonValue,
        context: &ShapeValue,
    ) -> Result<Resolution, Self::Error> {
        let ShapeValue::String(path) = &key.0 else {
            return Ok(Resolution::Absent {
                not_yet_known: false,
            });
        };
        let Some(found) = lookup_shape_path(context, path) else {
            return Ok(Resolution::Absent {
                not_yet_known: false,
            });
        };
        match shape_value_to_computed(found) {
            Ok(Some(computed)) => Ok(Resolution::Found(computed)),
            Ok(None) | Err(_) => Ok(Resolution::Absent {
                not_yet_known: false,
            }),
        }
    }

    fn resolve_lookup(
        &self,
        _table: &JsonValue,
        _keys: &[ComputedValue],
        _context: &ShapeValue,
    ) -> Result<Resolution, Self::Error> {
        Ok(Resolution::Absent {
            not_yet_known: false,
        })
    }

    fn resolve_collection(
        &self,
        collection: &JsonValue,
        context: &ShapeValue,
    ) -> Result<Vec<ShapeValue>, Self::Error> {
        let ShapeValue::String(path) = &collection.0 else {
            return Ok(Vec::new());
        };
        let Some(ShapeValue::Array(items)) = lookup_shape_path(context, path) else {
            return Ok(Vec::new());
        };
        Ok(items.clone())
    }
}

/// Evaluates a `trilean-eval` predicate JSON tree against each [`SessionEntry`] and returns
/// entries matching definite `true` (preserving indeterminate/false exclusion).
pub fn filter_entries(
    entries: &[SessionEntry],
    trilean_predicate: &Value,
) -> Result<Vec<SessionEntry>, Error> {
    let pred_shape = serde_value_to_shape(trilean_predicate)?;
    let node = read_predicate(&pred_shape).map_err(|issues| {
        Error::validation(
            "INVALID_TRILEAN_PREDICATE",
            format!("predicate failed trilean schema validation: {issues:?}"),
        )
    })?;
    let evaluator = Evaluator::new();

    let mut matched = Vec::new();
    for entry in entries {
        let mut entry_json = serde_json::to_value(entry).map_err(|err| {
            Error::codec(
                "ENTRY_SERIALIZE_ERROR",
                format!("failed serializing entry: {err}"),
            )
        })?;
        // Expose convenience `kind` alias & ensure finite JSON numbers cleanly convert to ShapeValue.
        if let Value::Object(ref mut map) = entry_json
            && !map.contains_key("seq_number")
        {
            map.insert(
                "seq_number".to_owned(),
                Value::Number(Number::from(entry.base().seq)),
            );
        }
        let ctx_shape = serde_value_to_shape(&entry_json)?;
        let res = evaluator
            .evaluate_predicate(&node, &ctx_shape, &EntryShapeResolvers)
            .map_err(|err| {
                Error::validation(
                    "TRILEAN_EVAL_ERROR",
                    format!("predicate evaluation failed: {err}"),
                )
            })?;
        if matches!(res, Evaluation::Definite(true)) {
            matched.push(entry.clone());
        }
    }

    Ok(matched)
}
