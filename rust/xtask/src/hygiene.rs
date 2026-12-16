//! Repository pure-Rust source guard ensuring zero committed `.ts`, `.tsx`, `.js`, `.mjs`,
//! `.cjs`, or `.py` files exist anywhere in `ExaDev/agent-session`.

use std::fs;
use std::path::{Path, PathBuf};

const PRUNED_DIRS: [&str; 4] = [".git", "target", "dist", "wheels"];
const DISALLOWED_EXTS: [&str; 6] = ["ts", "tsx", "js", "mjs", "cjs", "py"];

/// Walks the repository root (pruning `.git`, `rust/target`, `dist`, `wheels`) and fails if any
/// disallowed non-Rust source/script file is found.
pub fn run(args: &[String]) -> Result<(), String> {
    if !args.is_empty() {
        return Err("usage: cargo run -p xtask -- hygiene".to_owned());
    }
    let repo_root = repo_root()?;
    let mut violations = Vec::new();
    walk(&repo_root, &repo_root, &mut violations)?;
    violations.sort();
    if violations.is_empty() {
        println!("hygiene check passed: zero disallowed non-Rust source files found");
        Ok(())
    } else {
        Err(format!(
            "disallowed non-Rust files found:\n  {}",
            violations.join("\n  ")
        ))
    }
}

fn repo_root() -> Result<PathBuf, String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(Path::parent)
        .map(Path::to_path_buf)
        .ok_or_else(|| "xtask could not locate repository root".to_owned())
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|err| format!("{}: {err}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|err| err.to_string())?;
        let path = entry.path();
        let file_name = entry.file_name();
        let name = file_name.to_string_lossy();
        let file_type = entry
            .file_type()
            .map_err(|err| format!("{}: {err}", path.display()))?;
        if file_type.is_dir() {
            let is_rust_target = name == "target" && dir.file_name().is_some_and(|p| p == "rust");
            if (dir == root && PRUNED_DIRS.contains(&name.as_ref()))
                || is_rust_target
                || name == ".git"
            {
                continue;
            }
            walk(root, &path, out)?;
        } else if file_type.is_file()
            && let Some(ext) = path.extension().and_then(|e| e.to_str())
            && DISALLOWED_EXTS.contains(&ext)
        {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            out.push(rel);
        }
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn repo_passes_pure_rust_hygiene_check() {
        assert_eq!(run(&[]), Ok(()));
    }
}
