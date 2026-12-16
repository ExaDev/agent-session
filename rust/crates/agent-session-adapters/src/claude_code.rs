//! Native Anthropic Claude Code adapter enforcing `ExaDev/agent-shim` identity isolation,
//! loop-guarded `projects/` symlink discovery, strict `.superseded-*`/`.orphaned-*` archive
//! exclusion, subagent `.meta.json` sidecar persistence, and `sessions-index.json` attribution.

use crate::traits::{
    AdapterContext, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter, DiscoveredSession,
    collect_live_files_recursive, commit_atomic_files,
};
use agent_session_codecs::{
    ClaudeCodeNativeBundle, ClaudeSubagentTranscript, CodecDecodeOutput, decode_claude_code,
    encode_claude_code,
};
use agent_session_schema::{AgentSession, BuiltinHarness, Error, HarnessName};
use agent_session_store::is_archived_session_filename;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Native adapter for Anthropic Claude Code DAG JSONL logs and multi-identity roots.
#[derive(Debug, Clone, Default)]
pub struct ClaudeCodeAdapter;

fn is_claude_main_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if is_archived_session_filename(name) || !name.ends_with(".jsonl") {
        return false;
    }
    !path.components().any(|c| c.as_os_str() == "subagents")
}

fn stem_id(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("claude-session")
        .to_owned()
}

fn attribute_identity_for_path(target: &Path, ctx: &AdapterContext) -> Option<String> {
    if let Ok(profiles) = ctx.identity.list_identities() {
        for profile in profiles {
            if target.starts_with(&profile.claude_config_dir)
                || target.starts_with(&profile.root_dir)
            {
                return Some(profile.id);
            }
        }
    }
    ctx.identity
        .resolve_active_identity()
        .ok()
        .flatten()
        .map(|p| p.id)
}

fn read_subagents_from_dir(
    sub_dir: &Path,
    seen_agents: &mut BTreeSet<String>,
    ctx: &AdapterContext,
) -> Result<Vec<ClaudeSubagentTranscript>, Error> {
    let mut out = Vec::new();
    let Ok(children) = ctx.storage.read_dir_entries(sub_dir) else {
        return Ok(out);
    };
    for child in children {
        let Some(name) = child.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if is_archived_session_filename(name) || !name.ends_with(".jsonl") {
            continue;
        }
        let stem = name.strip_suffix(".jsonl").unwrap_or(name);
        let agent_id = stem.to_owned();
        if !seen_agents.insert(agent_id.clone()) {
            continue;
        }
        let bytes = ctx
            .storage
            .read_bytes_bounded(&child, ctx.limits.max_decompressed_bytes)?;
        let jsonl = String::from_utf8(bytes).map_err(|err| {
            Error::codec(
                "CLAUDE_SUBAGENT_INVALID_UTF8",
                format!("claude subagent '{}' invalid UTF-8: {err}", child.display()),
            )
        })?;
        let meta_path = sub_dir.join(format!("{stem}.meta.json"));
        let meta = if ctx.storage.exists(&meta_path) {
            ctx.storage
                .read_bytes_bounded(&meta_path, ctx.limits.max_frame_bytes)
                .ok()
                .and_then(|b| serde_json::from_slice::<Map<String, Value>>(&b).ok())
        } else {
            None
        };
        out.push(ClaudeSubagentTranscript {
            agent_id,
            jsonl,
            meta,
            spawned_by_entry_id: None,
            spawned_by_tool_call_id: None,
        });
    }
    Ok(out)
}

impl CustomAdapter for ClaudeCodeAdapter {
    fn harness(&self) -> HarnessName {
        HarnessName::Builtin(BuiltinHarness::ClaudeCode)
    }

    fn discover(
        &self,
        roots: &[PathBuf],
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let mut discovered = Vec::new();
        let mut seen_paths = BTreeSet::new();

        if roots.is_empty() {
            let mut profiles = ctx.identity.list_identities()?;
            if profiles.is_empty()
                && let Some(active) = ctx.identity.resolve_active_identity()?
            {
                profiles.push(active);
            }
            for profile in profiles {
                let project_files = ctx.identity.discover_claude_projects(&profile, false)?;
                for f in project_files {
                    if f.is_archive || !is_claude_main_file(&f.path) {
                        continue;
                    }
                    if !seen_paths.insert(f.path.clone()) {
                        continue;
                    }
                    let meta = ctx.storage.metadata_len_mtime(&f.path).ok();
                    discovered.push(DiscoveredSession {
                        harness: self.harness(),
                        native_session_id: stem_id(&f.path),
                        path: f.path,
                        identity_id: f.identity_id.or_else(|| Some(profile.id.clone())),
                        updated_at_unix_secs: meta.map(|(_, m)| m),
                        size_bytes: meta.map(|(len, _)| len),
                        is_compressed: false,
                    });
                }
            }
            return Ok(discovered);
        }

        let files = collect_live_files_recursive(roots, &*ctx.storage)?;
        for path in files {
            if !is_claude_main_file(&path) || !seen_paths.insert(path.clone()) {
                continue;
            }
            let meta = ctx.storage.metadata_len_mtime(&path).ok();
            let identity_id = attribute_identity_for_path(&path, ctx);
            discovered.push(DiscoveredSession {
                harness: self.harness(),
                native_session_id: stem_id(&path),
                path,
                identity_id,
                updated_at_unix_secs: meta.map(|(_, m)| m),
                size_bytes: meta.map(|(len, _)| len),
                is_compressed: false,
            });
        }
        Ok(discovered)
    }

    fn read(&self, target: &Path, ctx: &AdapterContext) -> Result<CodecDecodeOutput, Error> {
        let bytes = ctx
            .storage
            .read_bytes_bounded(target, ctx.limits.max_decompressed_bytes)?;
        let main_jsonl = String::from_utf8(bytes).map_err(|err| {
            Error::codec(
                "CLAUDE_INVALID_UTF8",
                format!(
                    "claude session '{}' contains invalid UTF-8: {err}",
                    target.display()
                ),
            )
        })?;

        let stem = stem_id(target);
        let mut subagents = Vec::new();
        let mut seen_agents = BTreeSet::new();
        let mut sessions_index_entry = None;
        let mut project_slug = None;

        if let Some(parent) = target.parent() {
            project_slug = parent
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_owned);
            let nested_sub = parent.join(&stem).join("subagents");
            subagents.extend(read_subagents_from_dir(&nested_sub, &mut seen_agents, ctx)?);
            let flat_sub = parent.join("subagents");
            subagents.extend(read_subagents_from_dir(&flat_sub, &mut seen_agents, ctx)?);

            let idx_path = parent.join("sessions-index.json");
            if ctx.storage.exists(&idx_path)
                && let Ok(idx_bytes) = ctx
                    .storage
                    .read_bytes_bounded(&idx_path, ctx.limits.max_decompressed_bytes)
                && let Ok(Value::Object(obj)) = serde_json::from_slice::<Value>(&idx_bytes)
            {
                if let Some(Value::Array(entries)) = obj.get("entries") {
                    sessions_index_entry = entries
                        .iter()
                        .find(|e| e.get("sessionId").and_then(Value::as_str) == Some(stem.as_str()))
                        .and_then(Value::as_object)
                        .cloned();
                } else {
                    sessions_index_entry = Some(obj);
                }
            }
        }

        let bundle = ClaudeCodeNativeBundle {
            main_jsonl,
            native_session_id: Some(stem),
            native_path: Some(target.to_string_lossy().into_owned()),
            cwd: None,
            project_slug,
            identity_id: attribute_identity_for_path(target, ctx),
            subagents,
            sessions_index_entry,
            desktop_manifest: None,
            workflow_manifests: None,
            file_history_refs: None,
        };
        decode_claude_code(&bundle, &ctx.limits)
    }

    fn write(
        &self,
        session: &AgentSession,
        target: &Path,
        opts: &AdapterWriteOptions,
        ctx: &AdapterContext,
    ) -> Result<AdapterWriteOutcome, Error> {
        let mut lower_opts = opts.lower_options.clone();
        lower_opts.target_harness = self.harness();
        let encoded = encode_claude_code(session, &lower_opts, &ctx.registry, &ctx.limits)?;

        let stem = stem_id(target);
        let mut files = vec![(target.to_path_buf(), encoded.native.main_jsonl.into_bytes())];
        if let Some(parent) = target.parent() {
            let sub_dir = parent.join(&stem).join("subagents");
            for sub in encoded.native.subagents {
                let safe_id = sub.agent_id.replace(['/', '\\'], "_");
                files.push((
                    sub_dir.join(format!("{safe_id}.jsonl")),
                    sub.jsonl.into_bytes(),
                ));
                if let Some(meta) = sub.meta {
                    let meta_bytes = serde_json::to_vec_pretty(&meta).map_err(|err| {
                        Error::codec(
                            "CLAUDE_META_ENCODE_ERR",
                            format!("failed serializing subagent meta: {err}"),
                        )
                    })?;
                    files.push((sub_dir.join(format!("{safe_id}.meta.json")), meta_bytes));
                }
            }
        }

        let watermark_seq = session.entries.last().map(|e| e.base().seq);
        commit_atomic_files(
            &session.session.id,
            &self.harness(),
            watermark_seq,
            &files,
            opts,
            encoded.fidelity_report,
            ctx,
        )
    }
}
