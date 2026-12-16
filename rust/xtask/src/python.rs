//! Builds the `agent-session` `abi3-py311` Python wheel via `maturin` into gitignored `wheels/`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::python_stubs;

/// Runs `python build`: verifies `agent_session.pyi` is up to date and invokes `maturin build`
/// into `<repo_root>/wheels`.
pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [cmd] if cmd == "build" => build_wheel(),
        _ => Err("usage: cargo run -p xtask -- python build".to_owned()),
    }
}

fn rust_dir() -> Result<PathBuf, String> {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| "xtask has no parent rust/ directory".to_owned())
}

fn build_wheel() -> Result<(), String> {
    python_stubs::run(&["--check".to_owned()])?;
    let rust = rust_dir()?;
    let root = rust
        .parent()
        .ok_or_else(|| "rust/ has no repository root parent".to_owned())?;
    let wheels_dir = root.join("wheels");
    if wheels_dir.exists() {
        fs::remove_dir_all(&wheels_dir)
            .map_err(|err| format!("{}: {err}", wheels_dir.display()))?;
    }
    fs::create_dir_all(&wheels_dir).map_err(|err| format!("{}: {err}", wheels_dir.display()))?;

    let manifest = rust.join("bindings/agent-session-py/Cargo.toml");
    let status = Command::new("maturin")
        .current_dir(root)
        .args(["build", "--release", "--locked", "--manifest-path"])
        .arg(&manifest)
        .arg("--out")
        .arg(&wheels_dir)
        .status()
        .map_err(|err| format!("failed invoking maturin: {err}"))?;
    if !status.success() {
        return Err(format!("maturin build failed with status {status}"));
    }
    println!("built abi3-py311 wheel into {}", wheels_dir.display());
    Ok(())
}
