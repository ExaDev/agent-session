//! Terminal setup, event loop, and guaranteed raw-mode restoration guard for the TUI.

use crate::state::AppState;
use crate::ui::render;
use agent_session::{Engine, Error, ErrorKind};
use crossterm::event::{self, Event, KeyEventKind};
use crossterm::execute;
use crossterm::terminal::{
    EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode, enable_raw_mode,
};
use ratatui::Terminal;
use ratatui::backend::CrosstermBackend;
use std::io;
use std::time::Duration;

struct TerminalGuard {
    active: bool,
}

impl TerminalGuard {
    fn enter() -> Result<Self, Error> {
        enable_raw_mode().map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "TUI_RAW_MODE_FAILED",
                format!("failed enabling terminal raw mode: {err}"),
            )
        })?;
        if let Err(err) = execute!(io::stdout(), EnterAlternateScreen) {
            let _ = disable_raw_mode();
            return Err(Error::new(
                ErrorKind::IoError,
                "TUI_ALTERNATE_SCREEN_FAILED",
                format!("failed entering alternate screen: {err}"),
            ));
        }
        Ok(Self { active: true })
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.active {
            let _ = disable_raw_mode();
            let _ = execute!(io::stdout(), LeaveAlternateScreen);
            self.active = false;
        }
    }
}

/// Runs the interactive four-view Agent Session TUI event loop using [`Engine`].
///
/// Installs zero global process signal handlers and always restores terminal raw mode on exit.
pub fn run_tui(engine: Engine) -> Result<(), Error> {
    let mut state = AppState::new(engine);
    let _ = state.refresh_sessions();

    let _guard = TerminalGuard::enter()?;
    let backend = CrosstermBackend::new(io::stdout());
    let mut terminal = Terminal::new(backend).map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "TUI_INIT_FAILED",
            format!("failed initializing ratatui terminal: {err}"),
        )
    })?;

    while !state.should_quit {
        terminal
            .draw(|frame| render(&state, frame))
            .map_err(|err| {
                Error::new(
                    ErrorKind::IoError,
                    "TUI_DRAW_FAILED",
                    format!("failed rendering TUI frame: {err}"),
                )
            })?;

        let has_event = event::poll(Duration::from_millis(100)).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "TUI_EVENT_POLL_FAILED",
                format!("failed polling terminal events: {err}"),
            )
        })?;
        if has_event {
            let ev = event::read().map_err(|err| {
                Error::new(
                    ErrorKind::IoError,
                    "TUI_EVENT_READ_FAILED",
                    format!("failed reading terminal event: {err}"),
                )
            })?;
            if let Event::Key(key) = ev
                && key.kind == KeyEventKind::Press
                && let Err(err) = state.handle_key(key)
            {
                state.status_line = format!("Error [{}]: {}", err.code, err.message);
            }
        }
    }

    Ok(())
}
