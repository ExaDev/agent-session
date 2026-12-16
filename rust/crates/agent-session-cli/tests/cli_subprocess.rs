//! Subprocess binary tests verifying compiled `agent-session` help output and exit codes.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

#[test]
fn compiled_binary_reports_help_and_clean_exit_codes() {
    let bin = env!("CARGO_BIN_EXE_agent-session");
    let help = std::process::Command::new(bin)
        .arg("--help")
        .output()
        .unwrap();
    assert_eq!(help.status.code(), Some(0));
    let stdout = String::from_utf8(help.stdout).unwrap();
    assert!(stdout.contains("convert"));
    assert!(stdout.contains("sync"));
    assert!(stdout.contains("tui"));
    assert!(stdout.contains("mcp"));

    let missing = std::process::Command::new(bin)
        .args([
            "inspect",
            "/tmp/definitely-nonexistent-agent-session-file.jsonl",
            "--harness",
            "codex",
        ])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
}
