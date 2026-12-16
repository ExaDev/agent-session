//! Native OpenAI Codex adapter (`~/.codex/sessions`, `.jsonl` and bounded `.jsonl.zst`,
//! sibling `subagents/` transcripts, `session_index.jsonl`, and `state_5.sqlite` metadata).

use crate::traits::{
    AdapterContext, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter, DiscoveredSession,
    collect_live_files_recursive, commit_atomic_files,
};
use agent_session_codecs::{
    CodecDecodeOutput, CodexNativeBundle, CodexSubagentRollout, decode_codex, encode_codex,
};
use agent_session_schema::{AgentSession, BuiltinHarness, Error, HarnessName};
use agent_session_store::{compress_zstd, open_readonly_wal_snapshot};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Native adapter for OpenAI Codex `.jsonl` and `.jsonl.zst` session rollouts.
#[derive(Debug, Clone, Default)]
pub struct CodexAdapter;

fn is_codex_rollout_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if name == "session_index.jsonl" {
        return false;
    }
    if path.components().any(|c| c.as_os_str() == "subagents") {
        return false;
    }
    name.ends_with(".jsonl") || name.ends_with(".jsonl.zst")
}

fn stem_rollout_id(path: &Path) -> String {
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("codex-session");
    name.strip_suffix(".jsonl.zst")
        .or_else(|| name.strip_suffix(".jsonl"))
        .unwrap_or(name)
        .to_owned()
}

fn read_optional_state_db_row(parent: &Path, rollout_id: &str) -> Option<Map<String, Value>> {
    let db_path = parent.join("state_5.sqlite");
    let conn = open_readonly_wal_snapshot(&db_path, Duration::from_millis(50)).ok()?;
    let mut stmt = conn
        .prepare("SELECT id, cwd, title FROM threads WHERE id = ?1 LIMIT 1")
        .ok()?;
    let row = stmt
        .query_row([rollout_id], |r| {
            let id: String = r.get(0)?;
            let cwd: Option<String> = r.get(1)?;
            let title: Option<String> = r.get(2)?;
            Ok((id, cwd, title))
        })
        .ok()?;
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(row.0));
    if let Some(cwd) = row.1 {
        map.insert("cwd".to_owned(), Value::String(cwd));
    }
    if let Some(title) = row.2 {
        map.insert("title".to_owned(), Value::String(title));
    }
    Some(map)
}

impl CustomAdapter for CodexAdapter {
    fn harness(&self) -> HarnessName {
        HarnessName::Builtin(BuiltinHarness::Codex)
    }

    fn discover(
        &self,
        roots: &[PathBuf],
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let search_roots = if roots.is_empty() {
            std::env::var_os("HOME")
                .map(|h| vec![PathBuf::from(h).join(".codex").join("sessions")])
                .unwrap_or_default()
        } else {
            roots.to_vec()
        };

        let files = collect_live_files_recursive(&search_roots, &*ctx.storage)?;
        let mut discovered = Vec::new();
        for path in files {
            if !is_codex_rollout_file(&path) {
                continue;
            }
            let meta = ctx.storage.metadata_len_mtime(&path).ok();
            let is_compressed = path
                .file_name()
                .and_then(|s| s.to_str())
                .is_some_and(|n| n.ends_with(".zst"));
            discovered.push(DiscoveredSession {
                harness: self.harness(),
                native_session_id: stem_rollout_id(&path),
                path,
                identity_id: None,
                updated_at_unix_secs: meta.map(|(_, m)| m),
                size_bytes: meta.map(|(len, _)| len),
                is_compressed,
            });
        }
        Ok(discovered)
    }

    fn read(&self, target: &Path, ctx: &AdapterContext) -> Result<CodecDecodeOutput, Error> {
        let is_zst = target
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(".zst"));
        let raw_bytes = if is_zst {
            ctx.storage.read_zstd_bounded(target, &ctx.limits)?
        } else {
            ctx.storage
                .read_bytes_bounded(target, ctx.limits.max_decompressed_bytes)?
        };
        let rollout_jsonl = String::from_utf8(raw_bytes).map_err(|err| {
            Error::codec(
                "CODEX_INVALID_UTF8",
                format!(
                    "codex rollout '{}' contains invalid UTF-8: {err}",
                    target.display()
                ),
            )
        })?;

        let rollout_id = stem_rollout_id(target);
        let mut subagent_rollouts = Vec::new();
        let mut session_index_entries = Vec::new();
        let mut state_db_thread = None;

        if let Some(parent) = target.parent() {
            let sub_dir = parent.join("subagents");
            if let Ok(sub_files) = ctx.storage.read_dir_entries(&sub_dir) {
                for sub_path in sub_files {
                    let Some(name) = sub_path.file_name().and_then(|s| s.to_str()) else {
                        continue;
                    };
                    if !name.ends_with(".jsonl") {
                        continue;
                    }
                    let sub_bytes = ctx
                        .storage
                        .read_bytes_bounded(&sub_path, ctx.limits.max_decompressed_bytes)?;
                    let sub_text = String::from_utf8(sub_bytes).map_err(|err| {
                        Error::codec(
                            "CODEX_SUBAGENT_INVALID_UTF8",
                            format!("subagent '{}' invalid UTF-8: {err}", sub_path.display()),
                        )
                    })?;
                    let stream_id = name.strip_suffix(".jsonl").unwrap_or(name).to_owned();
                    subagent_rollouts.push(CodexSubagentRollout {
                        stream_id,
                        rollout_jsonl: sub_text,
                        ..Default::default()
                    });
                }
            }

            let idx_path = parent.join("session_index.jsonl");
            if ctx.storage.exists(&idx_path)
                && let Ok(bytes) = ctx
                    .storage
                    .read_bytes_bounded(&idx_path, ctx.limits.max_decompressed_bytes)
                && let Ok(text) = String::from_utf8(bytes)
            {
                for line in text.lines() {
                    if let Ok(Value::Object(obj)) = serde_json::from_str::<Value>(line) {
                        session_index_entries.push(obj);
                    }
                }
            }

            state_db_thread = read_optional_state_db_row(parent, &rollout_id);
        }

        let bundle = CodexNativeBundle {
            rollout_jsonl,
            compressed_zst: is_zst,
            rollout_id: Some(rollout_id),
            native_path: Some(target.to_string_lossy().into_owned()),
            cwd: None,
            history_mode: None,
            state_db_thread,
            thread_history_projection_state: None,
            session_index_entries: if session_index_entries.is_empty() {
                None
            } else {
                Some(session_index_entries)
            },
            subagent_rollouts,
        };
        decode_codex(&bundle, &ctx.limits)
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
        let encoded = encode_codex(session, &lower_opts, &ctx.registry, &ctx.limits)?;

        let write_zst = target
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.ends_with(".zst"));
        let main_bytes = if write_zst {
            compress_zstd(encoded.native.rollout_jsonl.as_bytes(), 3)?
        } else {
            encoded.native.rollout_jsonl.into_bytes()
        };

        let mut files = vec![(target.to_path_buf(), main_bytes)];
        if let Some(parent) = target.parent() {
            for sub in encoded.native.subagent_rollouts {
                let safe_stream = sub.stream_id.replace(['/', '\\'], "_");
                let sub_path = parent
                    .join("subagents")
                    .join(format!("{safe_stream}.jsonl"));
                files.push((sub_path, sub.rollout_jsonl.into_bytes()));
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
