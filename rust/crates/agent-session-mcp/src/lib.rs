//! Read-only-by-default Model Context Protocol (MCP) server for `agent-session`.
//!
//! Exposes cross-harness discovery (`session_list`), redacted transcript/Trilean search
//! (`session_search`), redacted branch/transcript recall (`session_read`), structured handoff
//! extraction (`session_handoff`), and canonical read-only session resources
//! (`agent-session://sessions` and `agent-session://sessions/{id}`).

#![forbid(unsafe_code)]

pub mod router;
pub mod stdio;

pub use router::{
    JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, JsonRpcError, JsonRpcResponse,
    MCP_PROTOCOL_VERSION, MCP_RESOURCE_NOT_FOUND, McpRouter, McpServerConfig, READ_ONLY_TOOL_NAMES,
    RESOURCE_TEMPLATE_SESSION, RESOURCE_URI_SESSIONS,
};
pub use stdio::{serve_reader_writer, serve_stdio};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session_adapters::AdapterContext;
    use agent_session_schema::{BuiltinHarness, HarnessName, ResourceLimits};
    use agent_session_store::{
        ENV_AGENT_SHIM_HOME, ENV_AGENT_SHIM_IDENTITY_ID, ENV_CLAUDE_CONFIG_DIR, EnvSnapshot,
        FixedClockPort, IdentityProfile, InMemoryLockBackupPort, InMemoryStoragePort,
        StaticIdentityPort,
    };
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::path::PathBuf;
    use std::sync::Arc;

    const SECRET_CLAUDE_JSONL: &str = concat!(
        r#"{"type":"user","uuid":"u1","timestamp":"2026-10-01T14:22:10Z","sessionId":"sess-secret-1","cwd":"/home/alice/projects/secret-app","message":{"role":"user","content":"Connect with key sk-ant-api03-SECRETTOKEN1234567890ABCD and ghp_1234567890abcdef1234567890abcdef1234"}}"#,
        "\n",
        r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-10-01T14:22:12Z","sessionId":"sess-secret-1","cwd":"/home/alice/projects/secret-app","message":{"id":"msg_1","role":"assistant","content":[{"type":"thinking","thinking":"Plan migration carefully","signature":"SIG_SENSITIVE_BLOB_XYZ"},{"type":"text","text":"Updated auth config cleanly"}]}}"#,
        "\n"
    );

    const CODEX_JSONL: &str = concat!(
        r#"{"timestamp":"2026-10-02T09:00:00Z","ordinal":0,"type":"session_meta","payload":{"session_id":"codex-rollout-1","cwd":"/Users/alice/work/repo","cli_version":"0.159.2"}}"#,
        "\n",
        r#"{"timestamp":"2026-10-02T09:00:02Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Audit delta sync handoff"}]}}"#,
        "\n",
        r#"{"timestamp":"2026-10-02T09:00:04Z","ordinal":2,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"All round-trip invariants pass"}]}}"#,
        "\n"
    );

    fn work_profile() -> IdentityProfile {
        IdentityProfile {
            id: "work".to_owned(),
            root_dir: PathBuf::from("/home/alice/.agent-shim/identities/work"),
            claude_config_dir: PathBuf::from("/home/alice/.claude"),
            claude_task_list_id: None,
            is_legacy: false,
        }
    }

    fn setup_router() -> (McpRouter, Arc<InMemoryStoragePort>) {
        let mem = InMemoryStoragePort::new();
        let clock = Arc::new(FixedClockPort::new(1_700_000_100));
        let lock_backup = Arc::new(InMemoryLockBackupPort::new(mem.clone(), clock.clone()));
        let profile = work_profile();
        let identity = Arc::new(StaticIdentityPort::new(
            Some(profile.clone()),
            vec![profile],
        ));
        let storage = Arc::new(mem);

        storage.seed_file(
            "/home/alice/.claude/projects/demo/sess-secret-1.jsonl",
            SECRET_CLAUDE_JSONL.as_bytes().to_vec(),
            1_700_000_050,
        );
        storage.seed_file(
            "/home/alice/.codex/sessions/2026/10/02/rollout-2026-10-02-codex-rollout-1.jsonl",
            CODEX_JSONL.as_bytes().to_vec(),
            1_700_000_100,
        );
        // Seed an unrelated out-of-root file to verify path confinement rejects escapes.
        storage.seed_file(
            "/etc/shadow-mock",
            b"forbidden-data".to_vec(),
            1_700_000_010,
        );

        let mut roots: BTreeMap<HarnessName, Vec<PathBuf>> = BTreeMap::new();
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::ClaudeCode),
            vec![PathBuf::from("/home/alice/.claude")],
        );
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::Codex),
            vec![PathBuf::from("/home/alice/.codex/sessions")],
        );

        let config = McpServerConfig::with_roots(roots);
        let ctx = AdapterContext::with_ports(storage.clone(), lock_backup, identity, clock);
        (McpRouter::new(config, ctx), storage)
    }

    #[test]
    fn initialize_tools_list_and_mutating_tool_rejection() {
        let (router, _) = setup_router();

        let init = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 1,
                "method": "initialize",
                "params": { "protocolVersion": "2024-11-05" }
            }))
            .unwrap();
        let init_res = init.result.unwrap();
        assert_eq!(init_res["protocolVersion"], "2024-11-05");
        assert_eq!(init_res["serverInfo"]["name"], "agent-session-mcp");

        // Notification produces zero response.
        assert!(
            router
                .handle_value(&json!({
                    "jsonrpc": "2.0",
                    "method": "notifications/initialized"
                }))
                .is_none()
        );

        // Ping works.
        let ping = router
            .handle_value(&json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
            .unwrap();
        assert_eq!(ping.result.unwrap(), json!({}));

        // tools/list returns ONLY the 4 strictly read-only tools.
        let listed = router
            .handle_value(&json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list" }))
            .unwrap();
        let tools = listed.result.unwrap()["tools"].as_array().unwrap().clone();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(
            names,
            vec![
                "session_list",
                "session_search",
                "session_read",
                "session_handoff"
            ]
        );
        for tool in &tools {
            assert_eq!(tool["annotations"]["readOnlyHint"], true);
            assert_eq!(tool["annotations"]["destructiveHint"], false);
        }

        // Mutating / unknown tools are strictly rejected with -32601.
        for forbidden in ["session_sync", "convert", "rollback", "sync", "unknown"] {
            let err_resp = router
                .handle_value(&json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "tools/call",
                    "params": { "name": forbidden, "arguments": {} }
                }))
                .unwrap();
            let err = err_resp.error.unwrap();
            assert_eq!(err.code, JSONRPC_METHOD_NOT_FOUND);
        }
    }

    #[test]
    fn list_search_read_handoff_and_resources_enforce_redaction_and_confinement() {
        let (router, _) = setup_router();

        // 1. session_list returns both sessions, sorted newest-first, paths home-redacted.
        let list_resp = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 10,
                "method": "tools/call",
                "params": { "name": "session_list", "arguments": { "limit": 10 } }
            }))
            .unwrap();
        let list_struct = list_resp.result.unwrap()["structuredContent"].clone();
        assert_eq!(list_struct["count"], 2);
        let sessions = list_struct["sessions"].as_array().unwrap();
        assert_eq!(sessions[0]["harness"], "codex");
        assert_eq!(sessions[1]["harness"], "claude-code");
        let list_json = serde_json::to_string(&list_struct).unwrap();
        assert!(!list_json.contains("/home/alice"));
        assert!(!list_json.contains("/Users/alice"));
        assert!(!list_json.contains("sk-ant-api03"));

        // Verify session_list filtering by `cwd` and `since`.
        let list_filtered = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 101,
                "method": "tools/call",
                "params": {
                    "name": "session_list",
                    "arguments": {
                        "cwd": "/home/alice/projects",
                        "since": "2023-11-14T22:14:00Z"
                    }
                }
            }))
            .unwrap();
        let list_filtered_struct = list_filtered.result.unwrap()["structuredContent"].clone();
        assert_eq!(list_filtered_struct["count"], 1);
        assert_eq!(
            list_filtered_struct["sessions"][0]["harness"],
            "claude-code"
        );

        // 2. session_search supports `harnesses`, `kinds`, and `predicate` without leaking secrets.
        let search_resp = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 11,
                "method": "tools/call",
                "params": {
                    "name": "session_search",
                    "arguments": {
                        "query": "Updated auth config",
                        "harnesses": ["claude-code"],
                        "kinds": ["assistant_message"]
                    }
                }
            }))
            .unwrap();
        let search_struct = search_resp.result.unwrap()["structuredContent"].clone();
        assert_eq!(search_struct["match_count"], 1);
        let search_json = serde_json::to_string(&search_struct).unwrap();
        assert!(!search_json.contains("SIG_SENSITIVE_BLOB_XYZ"));
        assert!(!search_json.contains("sk-ant-api03"));
        assert!(!search_json.contains("ghp_1234567890"));

        // Exercise structured Trilean `predicate` in session_search.
        let pred_resp = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 111,
                "method": "tools/call",
                "params": {
                    "name": "session_search",
                    "arguments": {
                        "predicate": {
                            "kind": "textCompare",
                            "op": "equals",
                            "left": { "kind": "reference", "key": "kind" },
                            "right": { "kind": "textLiteral", "value": "user_message" }
                        }
                    }
                }
            }))
            .unwrap();
        let pred_struct = pred_resp.result.unwrap()["structuredContent"].clone();
        assert_eq!(pred_struct["match_count"], 2);

        // 3a. session_read with default `include_reasoning_text: false` strips reasoning completely,
        // redacts secrets/home paths, and strips raw origins.
        let claude_canonical_id = sessions[1]["session_id"].as_str().unwrap().to_owned();
        let read_default = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 12,
                "method": "tools/call",
                "params": {
                    "name": "session_read",
                    "arguments": {
                        "session_id": claude_canonical_id,
                        "from_seq": 0,
                        "limit": 10
                    }
                }
            }))
            .unwrap();
        let read_struct = read_default.result.unwrap()["structuredContent"].clone();
        let read_json = serde_json::to_string(&read_struct).unwrap();
        assert!(!read_json.contains("sk-ant-api03-SECRETTOKEN1234567890ABCD"));
        assert!(!read_json.contains("ghp_1234567890abcdef1234567890abcdef1234"));
        assert!(!read_json.contains("SIG_SENSITIVE_BLOB_XYZ"));
        assert!(!read_json.contains("Plan migration carefully"));
        assert!(!read_json.contains("/home/alice"));
        let entries = read_struct["entries"].as_array().unwrap();
        for entry in entries {
            assert!(entry["origin"].get("raw").is_none());
            assert!(entry["origin"].get("raw_protobuf_b64").is_none());
        }

        // 3b. `include_reasoning_text: true` preserves plain text while still stripping crypto signatures.
        let read_reasoning = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 121,
                "method": "tools/call",
                "params": {
                    "name": "session_read",
                    "arguments": {
                        "session_id": claude_canonical_id,
                        "include_reasoning_text": true,
                        "from_seq": 1,
                        "limit": 1
                    }
                }
            }))
            .unwrap();
        let rr_struct = read_reasoning.result.unwrap()["structuredContent"].clone();
        assert_eq!(rr_struct["entries"].as_array().unwrap().len(), 1);
        let rr_json = serde_json::to_string(&rr_struct).unwrap();
        assert!(rr_json.contains("Plan migration carefully"));
        assert!(!rr_json.contains("SIG_SENSITIVE_BLOB_XYZ"));

        // Path traversal / out-of-root path is blocked with error tool result.
        let escape_resp = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 13,
                "method": "tools/call",
                "params": {
                    "name": "session_read",
                    "arguments": { "path": "/home/alice/.claude/../../etc/shadow-mock" }
                }
            }))
            .unwrap();
        let escape_res = escape_resp.result.unwrap();
        assert_eq!(escape_res["isError"], true);
        assert!(
            escape_res["structuredContent"]["error"]["code"]
                .as_str()
                .unwrap()
                .contains("PATH_OUTSIDE_SEARCH_ROOTS")
        );

        // 4. session_handoff supports `max_tokens`, `include_plans: false`, `include_diffs: false`.
        let codex_canonical_id = sessions[0]["session_id"].as_str().unwrap().to_owned();
        let handoff_resp = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 14,
                "method": "tools/call",
                "params": {
                    "name": "session_handoff",
                    "arguments": {
                        "session_id": codex_canonical_id,
                        "target_harness": "strix",
                        "max_tokens": 512,
                        "include_plans": false,
                        "include_diffs": false
                    }
                }
            }))
            .unwrap();
        let handoff_res = handoff_resp.result.unwrap();
        assert_eq!(handoff_res["isError"], false);
        let handoff_struct = handoff_res["structuredContent"].clone();
        assert_eq!(handoff_struct["handoff"]["source_harness"], "codex");
        assert!(handoff_struct["handoff"]["latest_plan"].is_null());
        assert!(
            handoff_struct["handoff"]["file_changes"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        let handoff_json = serde_json::to_string(&handoff_struct).unwrap();
        assert!(!handoff_json.contains("/Users/alice"));

        // 5. resources/list, resources/templates/list, and resources/read work strictly read-only & redacted.
        let res_list = router
            .handle_value(&json!({ "jsonrpc": "2.0", "id": 15, "method": "resources/list" }))
            .unwrap();
        assert_eq!(
            res_list.result.unwrap()["resources"][0]["uri"],
            RESOURCE_URI_SESSIONS
        );
        let tpl_list = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 16,
                "method": "resources/templates/list"
            }))
            .unwrap();
        assert_eq!(
            tpl_list.result.unwrap()["resourceTemplates"][0]["uriTemplate"],
            RESOURCE_TEMPLATE_SESSION
        );

        let catalog_read = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 17,
                "method": "resources/read",
                "params": { "uri": RESOURCE_URI_SESSIONS }
            }))
            .unwrap();
        let catalog_text = catalog_read.result.unwrap()["contents"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        let catalog_parsed: Value = serde_json::from_str(&catalog_text).unwrap();
        assert_eq!(catalog_parsed.as_array().unwrap().len(), 2);

        let doc_read = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 18,
                "method": "resources/read",
                "params": { "uri": format!("agent-session://sessions/{claude_canonical_id}") }
            }))
            .unwrap();
        let doc_text = doc_read.result.unwrap()["contents"][0]["text"]
            .as_str()
            .unwrap()
            .to_owned();
        assert!(!doc_text.contains("sk-ant-api03"));
        assert!(!doc_text.contains("SIG_SENSITIVE_BLOB_XYZ"));

        let missing_read = router
            .handle_value(&json!({
                "jsonrpc": "2.0",
                "id": 19,
                "method": "resources/read",
                "params": { "uri": "agent-session://sessions/does-not-exist" }
            }))
            .unwrap();
        assert_eq!(missing_read.error.unwrap().code, MCP_RESOURCE_NOT_FOUND);
    }

    #[test]
    fn stdio_loop_handles_multiple_requests_notifications_and_frame_limits() {
        let mut limits = ResourceLimits::default();
        limits.max_frame_bytes = 256;
        let cfg = McpServerConfig {
            limits,
            ..McpServerConfig::default()
        };
        let mem = InMemoryStoragePort::new();
        let clock = Arc::new(FixedClockPort::new(1));
        let profile = work_profile();
        let router = McpRouter::new(
            cfg,
            AdapterContext::with_ports(
                Arc::new(mem.clone()),
                Arc::new(InMemoryLockBackupPort::new(mem, clock.clone())),
                Arc::new(StaticIdentityPort::new(
                    Some(profile.clone()),
                    vec![profile],
                )),
                clock,
            ),
        );

        let oversized = format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":99,\"method\":\"ping\",\"params\":{{\"pad\":\"{}\"}}}}\n",
            "x".repeat(300)
        );
        let input = format!(
            concat!(
                r#"{{"jsonrpc":"2.0","id":1,"method":"ping"}}"#,
                "\n",
                r#"{{"jsonrpc":"2.0","method":"notifications/initialized"}}"#,
                "\n",
                "{}",
                r#"{{"jsonrpc":"2.0","id":2,"method":"tools/list"}}"#,
                "\n"
            ),
            oversized
        );

        let mut output: Vec<u8> = Vec::new();
        serve_reader_writer(&router, Cursor::new(input.as_bytes()), &mut output).unwrap();
        let text = String::from_utf8(output).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        // Notification produced zero response, so 3 lines total.
        assert_eq!(lines.len(), 3);
        let r1: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(r1["id"], 1);
        assert_eq!(r1["result"], json!({}));

        let r_over: Value = serde_json::from_str(lines[1]).unwrap();
        assert_eq!(r_over["error"]["code"], JSONRPC_INVALID_REQUEST);

        let r2: Value = serde_json::from_str(lines[2]).unwrap();
        assert_eq!(r2["id"], 2);
        assert_eq!(r2["result"]["tools"].as_array().unwrap().len(), 4);

        // Verify env-based config derives isolated Claude root cleanly.
        let env_snap = EnvSnapshot::empty()
            .with_var("HOME", "/home/bob")
            .with_var(ENV_AGENT_SHIM_HOME, "/home/bob/.agent-shim")
            .with_var(ENV_AGENT_SHIM_IDENTITY_ID, "work")
            .with_var(ENV_CLAUDE_CONFIG_DIR, "/home/bob/.claude-use");
        let env_cfg = McpServerConfig::from_env_snapshot(&env_snap);
        let claude_roots = env_cfg
            .search_roots
            .get(&HarnessName::Builtin(BuiltinHarness::ClaudeCode))
            .unwrap();
        assert!(claude_roots.contains(&PathBuf::from("/home/bob/.claude-use")));
        assert!(claude_roots.contains(&PathBuf::from(
            "/home/bob/.agent-shim/identities/work/claude"
        )));
    }
}
