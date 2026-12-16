//! Interactive four-view Ratatui Terminal User Interface (`N20`) built strictly over the
//! public [`agent_session`] Rust facade library (`ADR-09`).
//!
//! Provides:
//! 1. Cross-harness session & identity browser with plain-text and `trilean` JSON filtering.
//! 2. Interactive `ExecutionStream`, `parent_id`/`logical_parent_id` DAG & timeline explorer.
//! 3. Side-by-side normalized IR, `EntryOrigin.raw` / `TunnelEnvelope`, and `FidelityReport` inspector.
//! 4. Dry-run confirmation modals before applying convert, sync, or rollback mutations.

#![forbid(unsafe_code)]

pub mod runner;
pub mod state;
pub mod ui;

pub use runner::run_tui;
pub use state::{AppState, SessionSummaryRow, ViewTab, WorkflowKind, WorkflowPreview};
pub use ui::render;

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use agent_session::{
        BuiltinHarness, Engine, FixedClockPort, HarnessName, IdentityProfile,
        InMemoryLockBackupPort, InMemoryStoragePort, StaticIdentityPort, StoragePort,
    };
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    const CODEX_SAMPLE: &str = concat!(
        r#"{"timestamp":"2026-10-01T14:22:10Z","ordinal":0,"type":"session_meta","payload":{"session_id":"tui-codex-1","cwd":"/workspace/alpha","cli_version":"0.159.2"}}"#,
        "\n",
        r#"{"timestamp":"2026-10-01T14:22:12Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Audit branch graph"}]}}"#,
        "\n",
        r#"{"timestamp":"2026-10-01T14:22:14Z","ordinal":2,"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Branch looks clean"}]}}"#,
        "\n"
    );

    const CLAUDE_SAMPLE: &str = concat!(
        r#"{"type":"user","uuid":"u1","timestamp":"2026-10-02T09:00:00Z","sessionId":"tui-claude-1","cwd":"/workspace/beta","message":{"role":"user","content":"Check permissions"}}"#,
        "\n",
        r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-10-02T09:00:02Z","sessionId":"tui-claude-1","cwd":"/workspace/beta","message":{"id":"m1","role":"assistant","content":[{"type":"thinking","thinking":"Reasoning check","signature":"sig123"},{"type":"text","text":"All clear"}]}}"#,
        "\n"
    );

    fn render_to_string(state: &AppState) -> String {
        let backend = TestBackend::new(120, 32);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| render(state, f)).unwrap();
        let buf = terminal.backend().buffer();
        let width = usize::from(buf.area.width);
        buf.content()
            .chunks(width)
            .map(|row| row.iter().map(|c| c.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn four_views_filtering_and_guided_workflow_modal_render_deterministically() {
        let mem = InMemoryStoragePort::new();
        let clock = Arc::new(FixedClockPort::new(1_765_880_000));
        let lock_backup = Arc::new(InMemoryLockBackupPort::new(mem.clone(), clock.clone()));
        let profile = IdentityProfile {
            id: "work-id".to_owned(),
            root_dir: PathBuf::from("/virt/.agent-shim/identities/work-id"),
            claude_config_dir: PathBuf::from("/virt/.claude"),
            claude_task_list_id: None,
            is_legacy: false,
        };
        let identity = Arc::new(StaticIdentityPort::new(
            Some(profile.clone()),
            vec![profile],
        ));
        let storage = Arc::new(mem);

        let codex_path = PathBuf::from("/virt/codex/2026/10/01/rollout-tui-codex-1.jsonl");
        let claude_path = PathBuf::from("/virt/.claude/projects/beta/tui-claude-1.jsonl");
        storage
            .write_atomic(&codex_path, CODEX_SAMPLE.as_bytes())
            .unwrap();
        storage
            .write_atomic(&claude_path, CLAUDE_SAMPLE.as_bytes())
            .unwrap();

        let mut search_roots = BTreeMap::new();
        search_roots.insert(
            HarnessName::Builtin(BuiltinHarness::Codex),
            vec![PathBuf::from("/virt/codex")],
        );
        search_roots.insert(
            HarnessName::Builtin(BuiltinHarness::ClaudeCode),
            vec![PathBuf::from("/virt/.claude")],
        );

        let engine = Engine::builder()
            .state_root("/virt/state")
            .with_storage_port(storage.clone())
            .with_lock_backup_port(lock_backup)
            .with_identity_port(identity)
            .with_clock_port(clock)
            .with_search_roots(search_roots)
            .build();

        let mut app = AppState::new(engine);
        app.refresh_sessions().unwrap();
        assert_eq!(app.sessions.len(), 2);

        // View 1: Browser displays both harness badges and identity attribution.
        let browser_frame = render_to_string(&app);
        assert!(browser_frame.contains("[1] Browser"));
        assert!(browser_frame.contains("[codex]"));
        assert!(browser_frame.contains("[claude-code]"));
        assert!(browser_frame.contains("work-id"));

        // Plain-text filter narrows cleanly to /workspace/beta.
        app.filter_input = "beta".to_owned();
        app.apply_filter();
        assert_eq!(app.filtered_indices.len(), 1);
        let filtered_browser = render_to_string(&app);
        assert!(filtered_browser.contains("Cross-Harness Sessions (1)"));
        assert!(filtered_browser.contains("tui-claude-1"));

        // JSON Trilean predicate filter selects sessions matching `assistant_message` and `claude-code`.
        app.filter_input = r#"{"kind":"allOf","operands":[{"kind":"textCompare","op":"equals","left":{"kind":"reference","key":"kind"},"right":{"kind":"textLiteral","value":"assistant_message"}},{"kind":"textCompare","op":"startsWith","left":{"kind":"reference","key":"origin.harness"},"right":{"kind":"textLiteral","value":"claude"}}]}"#.to_owned();
        app.apply_filter();
        assert_eq!(app.filtered_indices.len(), 1);
        app.load_selected_session().unwrap();

        // View 2: Explorer renders ExecutionStreams and parent_id DAG markers.
        app.handle_key(KeyEvent::new(KeyCode::Char('2'), KeyModifiers::NONE))
            .unwrap();
        let explorer_frame = render_to_string(&app);
        assert!(explorer_frame.contains("ExecutionStreams & Active Leaves"));
        assert!(explorer_frame.contains("Tree / DAG / Timeline"));
        assert!(explorer_frame.contains("[claude-code]"));

        // Advance to second entry (`a1` which has `parentUuid: u1`) and inspect DAG parent edge.
        app.handle_key(KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE))
            .unwrap();
        let explorer_entry2 = render_to_string(&app);
        assert!(explorer_entry2.contains("p=u1"));

        // View 3: Inspector renders Normalized IR, EntryOrigin.raw provenance, and FidelityReport.
        app.handle_key(KeyEvent::new(KeyCode::Char('3'), KeyModifiers::NONE))
            .unwrap();
        let inspector_frame = render_to_string(&app);
        assert!(inspector_frame.contains("Normalized Canonical IR"));
        assert!(inspector_frame.contains("Tunnel & Raw Provenance"));
        assert!(inspector_frame.contains("FidelityReport Degradations"));
        assert!(inspector_frame.contains("Origin Harness: claude-code"));

        // View 4: Dry-run convert preview modal -> Esc cancels with ZERO writes.
        let target_out = PathBuf::from("/virt/codex/2026/10/01/rollout-from-tui.jsonl");
        app.open_convert_preview(
            HarnessName::Builtin(BuiltinHarness::Codex),
            target_out.clone(),
            false,
            false,
        )
        .unwrap();
        let modal_frame = render_to_string(&app);
        assert!(modal_frame.contains("Confirm Convert -> codex"));
        assert!(modal_frame.contains("[y] Confirm & Apply"));
        assert!(modal_frame.contains("rollout-from-tui.jsonl"));
        assert!(!storage.exists(&target_out));

        app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))
            .unwrap();
        assert!(app.workflow_modal.is_none());
        assert!(!storage.exists(&target_out));

        // Re-open dry-run preview -> 'y' confirms & writes output atomically.
        app.open_convert_preview(
            HarnessName::Builtin(BuiltinHarness::Codex),
            target_out.clone(),
            false,
            false,
        )
        .unwrap();
        app.handle_key(KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.workflow_modal.is_none());
        assert!(storage.exists(&target_out));

        // 'q' sets quit flag cleanly.
        app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE))
            .unwrap();
        assert!(app.should_quit);
    }
}
