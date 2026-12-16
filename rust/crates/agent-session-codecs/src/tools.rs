//! Bidirectional `CanonicalToolName` <-> native tool-name table covering 100% of
//! `SPEC.md` Section 5.1 across all 7 built-in harnesses plus `DeclarativeMapper` fallback.

use agent_session_mapper::DeclarativeMapper;
use agent_session_schema::{BuiltinCanonicalTool, BuiltinHarness, CanonicalToolName, HarnessName};

const BUILTIN_PRIMITIVES: [BuiltinCanonicalTool; 12] = [
    BuiltinCanonicalTool::ReadFile,
    BuiltinCanonicalTool::WriteFile,
    BuiltinCanonicalTool::EditFile,
    BuiltinCanonicalTool::DeleteFile,
    BuiltinCanonicalTool::Shell,
    BuiltinCanonicalTool::Grep,
    BuiltinCanonicalTool::Glob,
    BuiltinCanonicalTool::ListDir,
    BuiltinCanonicalTool::WebSearch,
    BuiltinCanonicalTool::WebFetch,
    BuiltinCanonicalTool::SpawnAgent,
    BuiltinCanonicalTool::AskUser,
];

/// Returns the primary native tool identifier for a built-in canonical tool on `harness`,
/// implementing the exact matrix in `SPEC.md` Section 5.1.
#[must_use]
pub const fn builtin_canonical_to_native(
    harness: BuiltinHarness,
    canonical: BuiltinCanonicalTool,
) -> Option<&'static str> {
    use BuiltinCanonicalTool::*;
    use BuiltinHarness::*;
    let name = match (canonical, harness) {
        (ReadFile, Codex) => "read_file",
        (ReadFile, ClaudeCode) => "Read",
        (ReadFile, Agy) => "view_file",
        (ReadFile, Pi) => "read",
        (ReadFile, Kilo) => "read",
        (ReadFile, Strix) => "read_file",
        (ReadFile, T3Code) => "read_file",

        (WriteFile, Codex) => "write_file",
        (WriteFile, ClaudeCode) => "Write",
        (WriteFile, Agy) => "write_to_file",
        (WriteFile, Pi) => "write",
        (WriteFile, Kilo) => "write",
        (WriteFile, Strix) => "write_file",
        (WriteFile, T3Code) => "write_file",

        (EditFile, Codex) => "apply_patch",
        (EditFile, ClaudeCode) => "Edit",
        (EditFile, Agy) => "replace_file_content",
        (EditFile, Pi) => "edit",
        (EditFile, Kilo) => "edit",
        (EditFile, Strix) => "apply_patch",
        (EditFile, T3Code) => "edit_file",

        (DeleteFile, Codex) => "apply_patch",
        (DeleteFile, ClaudeCode) => "Bash",
        (DeleteFile, Agy) => "code_action",
        (DeleteFile, Pi) => "bash",
        (DeleteFile, Kilo) => "bash",
        (DeleteFile, Strix) => "shell",
        (DeleteFile, T3Code) => "delete_file",

        (Shell, Codex) => "exec_command",
        (Shell, ClaudeCode) => "Bash",
        (Shell, Agy) => "run_command",
        (Shell, Pi) => "bash",
        (Shell, Kilo) => "bash",
        (Shell, Strix) => "shell",
        (Shell, T3Code) => "shell",

        (Grep, Codex) => "grep_files",
        (Grep, ClaudeCode) => "Grep",
        (Grep, Agy) => "grep_search",
        (Grep, Pi) => "grep",
        (Grep, Kilo) => "grep",
        (Grep, Strix) => "grep",
        (Grep, T3Code) => "grep",

        (Glob, Codex) => "find_files",
        (Glob, ClaudeCode) => "Glob",
        (Glob, Agy) => "find_by_name",
        (Glob, Pi) => "find",
        (Glob, Kilo) => "glob",
        (Glob, Strix) => "find",
        (Glob, T3Code) => "glob",

        (ListDir, Codex) => "list_dir",
        (ListDir, ClaudeCode) => "Bash",
        (ListDir, Agy) => "list_dir",
        (ListDir, Pi) => "ls",
        (ListDir, Kilo) => "list",
        (ListDir, Strix) => "shell",
        (ListDir, T3Code) => "list_dir",

        (WebSearch, Codex) => "web_search",
        (WebSearch, ClaudeCode) => "WebSearch",
        (WebSearch, Agy) => "search_web",
        (WebSearch, Pi) => "web_search",
        (WebSearch, Kilo) => "websearch",
        (WebSearch, Strix) => "web_search",
        (WebSearch, T3Code) => "web_search",

        (WebFetch, Codex) => "open_page",
        (WebFetch, ClaudeCode) => "WebFetch",
        (WebFetch, Agy) => "read_url_content",
        (WebFetch, Pi) => "web_fetch",
        (WebFetch, Kilo) => "webfetch",
        (WebFetch, Strix) => "web_fetch",
        (WebFetch, T3Code) => "web_fetch",

        (SpawnAgent, Codex) => "spawn_agent",
        (SpawnAgent, ClaudeCode) => "Agent",
        (SpawnAgent, Agy) => "invoke_subagent",
        (SpawnAgent, Pi) => "subagent",
        (SpawnAgent, Kilo) => "task",
        (SpawnAgent, Strix) => "create_agent",
        (SpawnAgent, T3Code) => "spawn_agent",

        (AskUser, Codex) => "request_user_input",
        (AskUser, ClaudeCode) => "AskUserQuestion",
        (AskUser, Agy) => "ask_question",
        (AskUser, Pi) => "ask_user",
        (AskUser, Kilo) => "question",
        (AskUser, Strix) => "wait_for_user",
        (AskUser, T3Code) => "ask_user",

        (_, _) => return None,
    };
    Some(name)
}

/// Maps a built-in harness native tool identifier back to its primary [`BuiltinCanonicalTool`].
/// Where multiple canonical tools share one generic native shell tool (e.g., Claude `Bash` vs
/// `shell`/`delete_file`/`list_dir`, Codex `apply_patch`, Pi/Kilo `bash`, Strix `shell`),
/// prioritizes the primary exact primitive (`EditFile` / `Shell`).
#[must_use]
pub fn builtin_native_to_canonical(
    harness: BuiltinHarness,
    native_tool: &str,
) -> Option<BuiltinCanonicalTool> {
    use BuiltinCanonicalTool::*;
    use BuiltinHarness::*;
    match (harness, native_tool) {
        // Explicit disambiguations before table scan so `Shell` / `EditFile` take precedence.
        (ClaudeCode, "Bash") | (Pi, "bash") | (Kilo, "bash") | (Strix, "shell") => Some(Shell),
        (Codex, "apply_patch") => Some(EditFile),
        _ => BUILTIN_PRIMITIVES
            .iter()
            .copied()
            .find(|&tool| builtin_canonical_to_native(harness, tool) == Some(native_tool)),
    }
}

/// Maps any native tool identifier from built-in or extension harness into a [`CanonicalToolName`],
/// checking built-in table first and falling back to registered [`DeclarativeMapper`] aliases.
#[must_use]
pub fn native_tool_to_canonical(
    harness: &HarnessName,
    native_tool: &str,
    mapper: Option<&DeclarativeMapper>,
) -> Option<CanonicalToolName> {
    if let HarnessName::Builtin(b) = harness
        && let Some(canon) = builtin_native_to_canonical(*b, native_tool)
    {
        return Some(CanonicalToolName::Builtin(canon));
    }
    mapper.and_then(|m| m.resolve_tool_to_canonical(harness.as_str(), native_tool))
}

/// Maps a [`CanonicalToolName`] to a target harness's native tool name, checking registered
/// [`DeclarativeMapper`] aliases for extension harnesses or the built-in table otherwise.
#[must_use]
pub fn canonical_tool_to_native(
    harness: &HarnessName,
    canonical: &CanonicalToolName,
    mapper: Option<&DeclarativeMapper>,
) -> Option<String> {
    match harness {
        HarnessName::Builtin(b) => match canonical {
            CanonicalToolName::Builtin(builtin_tool) => {
                builtin_canonical_to_native(*b, *builtin_tool).map(str::to_owned)
            }
            CanonicalToolName::Extension(ext) => Some(ext.clone()),
            _ => None,
        },
        HarnessName::Extension(ext) => {
            mapper.and_then(|m| m.resolve_tool_to_native(ext.as_str(), canonical.as_str()))
        }
        _ => None,
    }
}

/// Iterates all 12 built-in primitive [`BuiltinCanonicalTool`] variants from `SPEC.md` 5.1.
#[must_use]
pub const fn all_builtin_primitive_tools() -> &'static [BuiltinCanonicalTool; 12] {
    &BUILTIN_PRIMITIVES
}
