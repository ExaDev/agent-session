//! Binary entry point for the unified `agent-session` CLI (`N26`).

#![forbid(unsafe_code)]
#![deny(missing_docs)]

use std::process::ExitCode;

fn main() -> ExitCode {
    ExitCode::from(agent_session_cli::run_process())
}
