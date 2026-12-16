//! Pure-Rust workspace automation CLI (`cargo run -p xtask -- <subcommand>`):
//!
//! - `npm build [--skip-native]`: builds unified `@exadev/agent-session` (`"."`/`"./wasm"` via
//!   `wasm-npm` `#init` + optional `"./native"` via `agent-session-napi`) into gitignored
//!   `dist/npm/agent-session`.
//! - `python-stubs [--check]`: generates or checks `rust/bindings/agent-session-py/agent_session.pyi`.
//! - `python build`: verifies PEP 561 stubs then builds `abi3-py311` wheel into gitignored `wheels/`.
//! - `hygiene`: enforces zero committed `.ts`/`.tsx`/`.js`/`.mjs`/`.cjs`/`.py` source files.

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod hygiene;
mod npm;
mod python;
mod python_stubs;

use std::env;
use std::process::ExitCode;

fn print_usage() {
    eprintln!(
        "usage: cargo run -p xtask -- <command>\n\
         \n\
         commands:\n\
         \x20 npm build [--skip-native]   Build unified @exadev/agent-session npm package into dist/npm/agent-session\n\
         \x20 python-stubs [--check]      Generate or check agent_session.pyi\n\
         \x20 python build                Verify stubs and build abi3-py311 wheel into wheels/\n\
         \x20 hygiene                     Verify zero disallowed non-Rust source files exist in git tree"
    );
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("npm") => npm::run(&args[1..]),
        Some("python-stubs") => python_stubs::run(&args[1..]),
        Some("python") => python::run(&args[1..]),
        Some("hygiene") => hygiene::run(&args[1..]),
        _ => {
            print_usage();
            Err("invalid or missing xtask subcommand".to_owned())
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("xtask error: {msg}");
            ExitCode::FAILURE
        }
    }
}
