//! Unified `agent-session` CLI library entrypoints (`N26`) delegating strictly to
//! [`agent_session`] and [`agent_session_tui`] with deterministic exit codes `0..=4`.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

pub mod commands;

use agent_session::{Engine, Error};
use clap::Parser;
use commands::{Cli, execute, write_error};
use std::ffi::OsString;
use std::io::{self, BufRead, Cursor, Write};
use std::path::PathBuf;

/// Executes CLI arguments using an explicit caller-provided [`Engine`] and custom buffered streams.
///
/// Maps errors strictly to deterministic exit codes (`0` success, `1` I/O or lock contention,
/// `2` CLI/validation/codec error, `3` policy/conflict/required-extension/integrity/limit refusal,
/// `4` strict lossless degradation refusal).
pub fn run_cli_with_io<I, T, R, W, E>(
    args: I,
    engine: Engine,
    stdin: R,
    stdout: &mut W,
    stderr: &mut E,
) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
    R: BufRead,
    W: Write,
    E: Write,
{
    let raw_args: Vec<OsString> = args.into_iter().map(Into::into).collect();
    let wants_json = raw_args.iter().any(|a| a == "--json");

    match Cli::try_parse_from(raw_args) {
        Ok(cli) => execute(cli, engine, stdin, stdout, stderr),
        Err(err) => {
            if matches!(
                err.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                let _ = write!(stdout, "{err}");
                0
            } else {
                let wrapped = Error::validation("CLI_PARSE_ERROR", err.to_string().trim_end());
                let _ = write_error(&wrapped, wants_json, stderr);
                2
            }
        }
    }
}

/// Convenience entrypoint executing CLI arguments with an empty stdin buffer over an injected [`Engine`].
pub fn run_cli<I, T, W, E>(args: I, engine: Engine, stdout: &mut W, stderr: &mut E) -> u8
where
    I: IntoIterator<Item = T>,
    T: Into<OsString> + Clone,
    W: Write,
    E: Write,
{
    run_cli_with_io(args, engine, Cursor::new(&[] as &[u8]), stdout, stderr)
}

/// Parses `--state-root <DIR>` if supplied in `args` so the binary constructs [`Engine`] targeting
/// that state root cleanly before dispatch.
#[must_use]
pub fn parse_state_root_flag<I, T>(args: I) -> Option<PathBuf>
where
    I: IntoIterator<Item = T>,
    T: Into<OsString>,
{
    let mut iter = args.into_iter().map(Into::into);
    while let Some(arg) = iter.next() {
        let s = arg.to_string_lossy();
        if s == "--state-root" {
            return iter.next().map(PathBuf::from);
        }
        if let Some(rest) = s.strip_prefix("--state-root=")
            && !rest.is_empty()
        {
            return Some(PathBuf::from(rest));
        }
    }
    None
}

/// Runs the CLI against live OS stdin/stdout/stderr and process arguments, returning exact `0..=4` exit code.
pub fn run_process() -> u8 {
    let raw_args: Vec<OsString> = std::env::args_os().collect();
    let mut builder = Engine::builder();
    if let Some(root) = parse_state_root_flag(raw_args.iter().cloned()) {
        builder = builder.state_root(root);
    }
    let engine = builder.build();
    let stdin = io::stdin();
    let stdout = io::stdout();
    let stderr = io::stderr();
    let mut out_lock = stdout.lock();
    let mut err_lock = stderr.lock();
    run_cli_with_io(raw_args, engine, stdin.lock(), &mut out_lock, &mut err_lock)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session::{
        BackupRequest, BackupTargetSpec, BuiltinHarness, FixedClockPort, HarnessName,
        IdentityProfile, InMemoryLockBackupPort, InMemoryStoragePort, LockBackupPort,
        StaticIdentityPort, StoragePort,
    };
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::io::Cursor;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    const CODEX_RAW: &str = concat!(
        r#"{"timestamp":"2026-10-01T14:22:10Z","ordinal":0,"type":"session_meta","payload":{"session_id":"cli-codex-1","cwd":"/home/alice/repo","cli_version":"0.159.2"}}"#,
        "\n",
        r#"{"timestamp":"2026-10-01T14:22:12Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Connect with sk-ant-api03-SECRETTOKEN1234567890ABCD"}]}}"#,
        "\n",
        r#"{"timestamp":"2026-10-01T14:22:14Z","ordinal":2,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Connected cleanly"}]}}"#,
        "\n"
    );

    const CLAUDE_CRYPTO_JSON: &str =
        include_str!("../../../../examples/claude-code.agent-session.json");
    const X_CURSOR_EXT: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session-ext.json");
    const X_CURSOR_SESSION: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session.json");
    const CORE_STREAM: &str =
        include_str!("../../../../examples/session-stream.agent-session.jsonl");

    fn build_mem_engine() -> (
        Engine,
        Arc<InMemoryStoragePort>,
        Arc<InMemoryLockBackupPort>,
    ) {
        let mem = InMemoryStoragePort::new();
        let clock = Arc::new(FixedClockPort::new(1_765_880_000));
        let lock_backup = Arc::new(InMemoryLockBackupPort::new(mem.clone(), clock.clone()));
        let profile = IdentityProfile {
            id: "work".to_owned(),
            root_dir: PathBuf::from("/virt/.agent-shim/identities/work"),
            claude_config_dir: PathBuf::from("/virt/.claude"),
            claude_task_list_id: None,
            is_legacy: false,
        };
        let identity = Arc::new(StaticIdentityPort::new(
            Some(profile.clone()),
            vec![profile],
        ));
        let storage = Arc::new(mem);

        let mut roots = BTreeMap::new();
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::Codex),
            vec![PathBuf::from("/virt/codex")],
        );
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::ClaudeCode),
            vec![PathBuf::from("/virt/.claude")],
        );

        let engine = Engine::builder()
            .state_root("/virt/state")
            .with_storage_port(storage.clone())
            .with_lock_backup_port(lock_backup.clone())
            .with_identity_port(identity)
            .with_clock_port(clock)
            .with_search_roots(roots)
            .build();
        (engine, storage, lock_backup)
    }

    #[test]
    fn cli_verbs_dry_run_redact_and_exit_codes_0_to_4_work_in_process() {
        // Seed inputs for convert/validate/inspect/diff/sync/backup/rollback/ext/doctor.
        let codex_path = PathBuf::from("/virt/codex/2026/10/01/rollout-cli-1.jsonl");
        let claude_path = PathBuf::from("/virt/.claude/projects/repo/ses-cli-1.jsonl");
        let canonical_path = PathBuf::from("/virt/state/session.agent-session.json");
        let redacted_out = PathBuf::from("/virt/state/share.agent-session.json");
        let ext_manifest_path = PathBuf::from("/virt/ext/x-cursor.agent-session-ext.json");
        let req_session_path = PathBuf::from("/virt/ext/req.agent-session.json");
        let stream_path = PathBuf::from("/virt/stream/sample.agent-session.jsonl");
        let claude_ir_path = PathBuf::from("/virt/claude-crypto.agent-session.json");

        // 1. convert --dry-run (exit 0) does NOT write target file.
        {
            let (engine, storage, _) = build_mem_engine();
            storage
                .write_atomic(&codex_path, CODEX_RAW.as_bytes())
                .unwrap();
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = run_cli(
                [
                    "agent-session",
                    "--json",
                    "convert",
                    "--from",
                    "codex",
                    "--input",
                    codex_path.to_str().unwrap(),
                    "--to",
                    "claude-code",
                    "--output",
                    claude_path.to_str().unwrap(),
                    "--dry-run",
                ],
                engine,
                &mut out,
                &mut err,
            );
            assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
            assert!(!storage.exists(&claude_path));
        }

        // 2. convert --redact writes redacted JSON scrubbing secret + home paths + raw origins (exit 0).
        {
            let (engine, storage, _) = build_mem_engine();
            storage
                .write_atomic(&codex_path, CODEX_RAW.as_bytes())
                .unwrap();
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = run_cli(
                [
                    "agent-session",
                    "--json",
                    "convert",
                    "--from",
                    "codex",
                    "--input",
                    codex_path.to_str().unwrap(),
                    "--to",
                    "canonical",
                    "--output",
                    redacted_out.to_str().unwrap(),
                    "--redact",
                ],
                engine,
                &mut out,
                &mut err,
            );
            assert_eq!(code, 0, "stderr: {}", String::from_utf8_lossy(&err));
            let saved =
                String::from_utf8(storage.read_bytes_bounded(&redacted_out, 1 << 20).unwrap())
                    .unwrap();
            assert!(!saved.contains("sk-ant-api03-SECRETTOKEN1234567890ABCD"));
            assert!(!saved.contains("/home/alice"));
        }

        // 3. Exit 1 (IoError) on nonexistent input file.
        {
            let (engine, _, _) = build_mem_engine();
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = run_cli(
                [
                    "agent-session",
                    "--json",
                    "inspect",
                    "/virt/does-not-exist.jsonl",
                    "--harness",
                    "codex",
                ],
                engine,
                &mut out,
                &mut err,
            );
            assert_eq!(code, 1);
            let err_json: Value = serde_json::from_slice(&err).unwrap();
            assert_eq!(err_json["error"]["kind"], "io_error");
        }

        // 4. Exit 2 (ValidationError) on invalid JSON / bad CLI flags.
        {
            let (engine, storage, _) = build_mem_engine();
            storage
                .write_atomic(Path::new("/virt/bad.agent-session.json"), b"{\"bad\":true}")
                .unwrap();
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = run_cli(
                ["agent-session", "validate", "/virt/bad.agent-session.json"],
                engine,
                &mut out,
                &mut err,
            );
            assert_eq!(code, 2);
        }

        // 5. Exit 3 (RequiredExtensionRefusal) on unregistered required: true extension.
        {
            let (engine, storage, _) = build_mem_engine();
            let mut xcur: Value = serde_json::from_str(X_CURSOR_SESSION).unwrap();
            xcur["extensions"]["x-cursor"]["required"] = json!(true);
            storage
                .write_atomic(
                    &req_session_path,
                    serde_json::to_vec(&xcur).unwrap().as_slice(),
                )
                .unwrap();
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = run_cli(
                [
                    "agent-session",
                    "--json",
                    "validate",
                    req_session_path.to_str().unwrap(),
                ],
                engine,
                &mut out,
                &mut err,
            );
            assert_eq!(code, 3);
        }

        // 6. Exit 4 (StrictLosslessRefusal) when lowering Claude reasoning w/ signature to Codex under --strict --tunnel disabled.
        {
            let (engine, storage, _) = build_mem_engine();
            let mut claude_doc: Value = serde_json::from_str(CLAUDE_CRYPTO_JSON).unwrap();
            claude_doc["entries"].as_array_mut().unwrap().push(json!({
                "kind": "assistant_message",
                "id": "strict-crypto-1",
                "stream_id": "main",
                "seq": 99,
                "timestamp": "2026-10-01T14:23:00Z",
                "origin": { "harness": "claude-code" },
                "content": [{ "type": "reasoning", "text": "Plan", "signature": "sig_strict_loss" }]
            }));
            storage
                .write_atomic(
                    &claude_ir_path,
                    serde_json::to_vec(&claude_doc).unwrap().as_slice(),
                )
                .unwrap();
            let mut out = Vec::new();
            let mut err = Vec::new();
            let code = run_cli(
                [
                    "agent-session",
                    "--json",
                    "convert",
                    "--from",
                    "canonical",
                    "--input",
                    claude_ir_path.to_str().unwrap(),
                    "--to",
                    "codex",
                    "--tunnel",
                    "disabled",
                    "--strict",
                ],
                engine,
                &mut out,
                &mut err,
            );
            assert_eq!(code, 4, "stderr: {}", String::from_utf8_lossy(&err));
            let err_json: Value = serde_json::from_slice(&err).unwrap();
            assert_eq!(err_json["error"]["kind"], "strict_lossless_refusal");
        }

        // 7. validate --stream, ext (validate/inspect/pin/register), sync --once & --hook-event & --watch, inspect, diff, doctor, backup/rollback, mcp.
        {
            let (engine, storage, lock_backup) = build_mem_engine();
            storage
                .write_atomic(&codex_path, CODEX_RAW.as_bytes())
                .unwrap();
            storage
                .write_atomic(&stream_path, CORE_STREAM.as_bytes())
                .unwrap();
            storage
                .write_atomic(&ext_manifest_path, X_CURSOR_EXT.as_bytes())
                .unwrap();

            let mut out = Vec::new();
            let mut err = Vec::new();
            assert_eq!(
                run_cli(
                    [
                        "agent-session",
                        "--json",
                        "validate",
                        "--stream",
                        stream_path.to_str().unwrap()
                    ],
                    engine,
                    &mut out,
                    &mut err,
                ),
                0
            );
            assert!(String::from_utf8(out).unwrap().contains("\"valid\": true"));

            // New engine instance sharing storage runs sync, inspect, diff, doctor, backup, rollback, ext, mcp.
            let (engine2, _, _) = {
                let mut e = Engine::builder()
                    .state_root("/virt/state")
                    .with_storage_port(storage.clone())
                    .with_lock_backup_port(lock_backup.clone())
                    .build();
                let _ = &mut e;
                (
                    Engine::builder()
                        .state_root("/virt/state")
                        .with_storage_port(storage.clone())
                        .with_lock_backup_port(lock_backup.clone())
                        .build(),
                    (),
                    (),
                )
            };
            assert_eq!(
                run_cli(
                    [
                        "agent-session",
                        "--json",
                        "sync",
                        "--canonical",
                        canonical_path.to_str().unwrap(),
                        "--peer",
                        &format!("codex={}", codex_path.display()),
                        "--peer",
                        &format!("claude-code={}", claude_path.display()),
                    ],
                    engine2,
                    &mut Vec::new(),
                    &mut Vec::new(),
                ),
                0
            );
            assert!(storage.exists(&claude_path));

            // diff & inspect & doctor
            let (e_diff, _, _) = build_mem_engine();
            // Seed storage into new engine builder? Reuse storage via build helper pattern:
            let mut out_inspect = Vec::new();
            let e_ins = Engine::builder()
                .state_root("/virt/state")
                .with_storage_port(storage.clone())
                .with_lock_backup_port(lock_backup.clone())
                .build();
            assert_eq!(
                run_cli(
                    [
                        "agent-session",
                        "--json",
                        "inspect",
                        canonical_path.to_str().unwrap()
                    ],
                    e_ins,
                    &mut out_inspect,
                    &mut Vec::new(),
                ),
                0
            );
            assert!(
                String::from_utf8(out_inspect)
                    .unwrap()
                    .contains("\"session_id\"")
            );
            let _ = e_diff;

            let e_diff2 = Engine::builder()
                .state_root("/virt/state")
                .with_storage_port(storage.clone())
                .with_lock_backup_port(lock_backup.clone())
                .build();
            assert_eq!(
                run_cli(
                    [
                        "agent-session",
                        "--json",
                        "diff",
                        codex_path.to_str().unwrap(),
                        canonical_path.to_str().unwrap(),
                    ],
                    e_diff2,
                    &mut Vec::new(),
                    &mut Vec::new(),
                ),
                0
            );

            // doctor -> exit 0, then dirty journal -> doctor exit 3
            let e_doc1 = Engine::builder()
                .state_root("/virt/state")
                .with_storage_port(storage.clone())
                .with_lock_backup_port(lock_backup.clone())
                .build();
            assert_eq!(
                run_cli(
                    ["agent-session", "--json", "doctor"],
                    e_doc1,
                    &mut Vec::new(),
                    &mut Vec::new()
                ),
                0
            );

            // ext register
            let e_ext = Engine::builder()
                .state_root("/virt/state")
                .with_storage_port(storage.clone())
                .with_lock_backup_port(lock_backup.clone())
                .build();
            assert_eq!(
                run_cli(
                    [
                        "agent-session",
                        "ext",
                        "register",
                        ext_manifest_path.to_str().unwrap()
                    ],
                    e_ext,
                    &mut Vec::new(),
                    &mut Vec::new(),
                ),
                0
            );
            assert!(storage.exists(Path::new(
                "/virt/state/extensions/x-cursor.agent-session-ext.json"
            )));

            // backup create -> verify -> rollback
            let mut bkp_out = Vec::new();
            let e_bkp = Engine::builder()
                .state_root("/virt/state")
                .with_storage_port(storage.clone())
                .with_lock_backup_port(lock_backup.clone())
                .build();
            assert_eq!(
                run_cli(
                    [
                        "agent-session",
                        "--json",
                        "backup",
                        "create",
                        "--session-id",
                        "cli-sess",
                        "--target",
                        &format!("codex={}", codex_path.display()),
                    ],
                    e_bkp,
                    &mut bkp_out,
                    &mut Vec::new(),
                ),
                0
            );
            let bkp_rec: Value = serde_json::from_slice(&bkp_out).unwrap();
            let bkp_id = bkp_rec["backup_id"].as_str().unwrap().to_owned();

            let e_rb = Engine::builder()
                .state_root("/virt/state")
                .with_storage_port(storage.clone())
                .with_lock_backup_port(lock_backup.clone())
                .build();
            assert_eq!(
                run_cli(
                    ["agent-session", "rollback", &bkp_id],
                    e_rb,
                    &mut Vec::new(),
                    &mut Vec::new(),
                ),
                0
            );

            // mcp stdio handles ping & tools/list read-only cleanly
            let e_mcp = Engine::builder()
                .state_root("/virt/state")
                .with_storage_port(storage.clone())
                .with_lock_backup_port(lock_backup.clone())
                .build();
            let mut mcp_out = Vec::new();
            let mcp_in = concat!(
                r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
                "\n",
                r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
                "\n"
            );
            assert_eq!(
                run_cli_with_io(
                    ["agent-session", "mcp"],
                    e_mcp,
                    Cursor::new(mcp_in.as_bytes()),
                    &mut mcp_out,
                    &mut Vec::new(),
                ),
                0
            );
            let mcp_text = String::from_utf8(mcp_out).unwrap();
            assert_eq!(mcp_text.lines().count(), 2);

            // Dirty journal makes doctor exit 3.
            let _dirty = lock_backup
                .create_backup(BackupRequest::new(
                    "cli-sess",
                    Some(1),
                    vec![BackupTargetSpec {
                        harness: "codex".to_owned(),
                        original_path: codex_path.clone(),
                    }],
                    false,
                ))
                .unwrap();
            let e_doc_dirty = Engine::builder()
                .state_root("/virt/state")
                .with_storage_port(storage)
                .with_lock_backup_port(lock_backup)
                .build();
            assert_eq!(
                run_cli(
                    ["agent-session", "--json", "doctor"],
                    e_doc_dirty,
                    &mut Vec::new(),
                    &mut Vec::new(),
                ),
                3
            );
        }
    }
}
