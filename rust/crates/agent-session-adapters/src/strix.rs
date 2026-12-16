//! Native Strix (`strix`) SQLite + coordinator snapshot adapter (`agents.db`, `.state/agents.json`,
//! `approval-history/<hash>.jsonl`, `vulnerabilities.json`, and `read_strix_fingerprint`).

use crate::traits::{
    AdapterContext, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter, DiscoveredSession,
    collect_live_files_recursive, commit_sqlite_and_sidecars,
};
use agent_session_codecs::{
    CodecDecodeOutput, StrixMessageRow, StrixNativeBundle, compute_strix_fingerprint, decode_strix,
    encode_strix,
};
use agent_session_schema::{
    AgentSession, BuiltinHarness, Error, HarnessName, NativeRowId, StrixCoordinatorSnapshot,
};
use agent_session_store::{map_sqlite_error, open_readonly_wal_snapshot};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Native adapter for Strix `agents.db` SQLite databases paired with coordinator/approval sidecars.
#[derive(Debug, Clone, Default)]
pub struct StrixAdapter;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct StrixRunMetaSidecar {
    #[serde(default)]
    run_name: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    user_instruction: Option<String>,
    #[serde(default)]
    targets_info: Vec<Map<String, Value>>,
    #[serde(default)]
    approval_history_path_hash: Option<String>,
    #[serde(default)]
    destructive_compaction_count: Option<u64>,
}

struct StrixLayout {
    run_dir: PathBuf,
    db_path: PathBuf,
    coord_path: PathBuf,
    run_meta_path: PathBuf,
    vulns_path: PathBuf,
    approval_dir: PathBuf,
}

fn resolve_strix_layout(target: &Path) -> StrixLayout {
    let is_db_file = target
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|n| n.ends_with(".db") || n.ends_with(".sqlite"));
    let (run_dir, db_path) = if is_db_file {
        (
            target
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .to_path_buf(),
            target.to_path_buf(),
        )
    } else {
        (target.to_path_buf(), target.join("agents.db"))
    };
    let state_dir = run_dir.join(".state");
    StrixLayout {
        coord_path: state_dir.join("agents.json"),
        run_meta_path: state_dir.join("run_meta.json"),
        vulns_path: run_dir.join("vulnerabilities.json"),
        approval_dir: run_dir.join("approval-history"),
        run_dir,
        db_path,
    }
}

fn read_agent_messages_from_conn(
    conn: &rusqlite::Connection,
) -> Result<Vec<StrixMessageRow>, Error> {
    let mut exists_stmt = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type='table' AND name='agent_messages' LIMIT 1")
        .map_err(|e| map_sqlite_error(e, "check agent_messages table"))?;
    let mut exists_rows = exists_stmt
        .query([])
        .map_err(|e| map_sqlite_error(e, "query agent_messages existence"))?;
    if exists_rows
        .next()
        .map_err(|e| map_sqlite_error(e, "step sqlite_master"))?
        .is_none()
    {
        return Ok(Vec::new());
    }

    let mut stmt = conn
        .prepare(
            "SELECT id, agent_id, seq, role, content_json, timestamp, native_type, raw_json
             FROM agent_messages ORDER BY id ASC",
        )
        .map_err(|e| map_sqlite_error(e, "prepare select agent_messages"))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| map_sqlite_error(e, "query agent_messages"))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| map_sqlite_error(e, "iterate agent_messages"))?
    {
        let id: i64 = row.get(0).map_err(|e| map_sqlite_error(e, "get id"))?;
        let agent_id: String = row
            .get(1)
            .map_err(|e| map_sqlite_error(e, "get agent_id"))?;
        let seq_i64: i64 = row.get(2).map_err(|e| map_sqlite_error(e, "get seq"))?;
        let seq = u64::try_from(seq_i64).unwrap_or(0);
        let role: String = row.get(3).map_err(|e| map_sqlite_error(e, "get role"))?;
        let content_raw: String = row
            .get(4)
            .map_err(|e| map_sqlite_error(e, "get content_json"))?;
        let content: Value = serde_json::from_str(&content_raw).map_err(|e| {
            Error::codec(
                "STRIX_CONTENT_JSON_ERR",
                format!("invalid content_json in agent_messages row {id}: {e}"),
            )
        })?;
        let timestamp: Option<String> = row
            .get(5)
            .map_err(|e| map_sqlite_error(e, "get timestamp"))?;
        let native_type: Option<String> = row
            .get(6)
            .map_err(|e| map_sqlite_error(e, "get native_type"))?;
        let raw_str: Option<String> = row
            .get(7)
            .map_err(|e| map_sqlite_error(e, "get raw_json"))?;
        let raw = match raw_str {
            Some(s) if !s.trim().is_empty() => {
                Some(serde_json::from_str::<Map<String, Value>>(&s).map_err(|e| {
                    Error::codec(
                        "STRIX_RAW_JSON_ERR",
                        format!("invalid raw_json in agent_messages row {id}: {e}"),
                    )
                })?)
            }
            _ => None,
        };
        out.push(StrixMessageRow {
            id,
            agent_id,
            seq,
            role,
            content,
            timestamp,
            native_type,
            raw,
        });
    }
    Ok(out)
}

/// Opens `db_path` read-only (`WAL`-safe) and computes the Strix destructive-compaction fingerprint
/// `(native_row_count, native_first_row_id, native_first_row_hash)` over `agent_messages`.
pub fn read_strix_fingerprint(
    db_path: &Path,
) -> Result<(u64, Option<NativeRowId>, Option<String>), Error> {
    let conn = open_readonly_wal_snapshot(db_path, Duration::from_millis(250))?;
    let rows = read_agent_messages_from_conn(&conn)?;
    compute_strix_fingerprint(&rows)
}

impl CustomAdapter for StrixAdapter {
    fn harness(&self) -> HarnessName {
        HarnessName::Builtin(BuiltinHarness::Strix)
    }

    fn discover(
        &self,
        roots: &[PathBuf],
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let search_roots = if roots.is_empty() {
            std::env::var_os("HOME")
                .map(|h| vec![PathBuf::from(h).join(".strix").join("runs")])
                .unwrap_or_default()
        } else {
            roots.to_vec()
        };

        let files = collect_live_files_recursive(&search_roots, &*ctx.storage)?;
        let mut discovered = Vec::new();
        for path in files {
            if path.file_name().and_then(|s| s.to_str()) != Some("agents.db") {
                continue;
            }
            let meta = ctx.storage.metadata_len_mtime(&path).ok();
            let run_name = path
                .parent()
                .and_then(|p| p.file_name())
                .and_then(|s| s.to_str())
                .unwrap_or("strix-run")
                .to_owned();
            discovered.push(DiscoveredSession {
                harness: self.harness(),
                native_session_id: run_name,
                path,
                identity_id: None,
                updated_at_unix_secs: meta.map(|(_, m)| m),
                size_bytes: meta.map(|(len, _)| len),
                is_compressed: false,
            });
        }
        Ok(discovered)
    }

    fn read(&self, target: &Path, ctx: &AdapterContext) -> Result<CodecDecodeOutput, Error> {
        let layout = resolve_strix_layout(target);
        let conn = open_readonly_wal_snapshot(&layout.db_path, Duration::from_millis(250))?;
        let agent_messages = read_agent_messages_from_conn(&conn)?;

        let run_meta: StrixRunMetaSidecar = if ctx.storage.exists(&layout.run_meta_path) {
            let b = ctx
                .storage
                .read_bytes_bounded(&layout.run_meta_path, ctx.limits.max_decompressed_bytes)?;
            serde_json::from_slice(&b).map_err(|e| {
                Error::codec(
                    "STRIX_RUN_META_ERR",
                    format!("invalid '{}': {e}", layout.run_meta_path.display()),
                )
            })?
        } else {
            StrixRunMetaSidecar::default()
        };

        let coordinator_snapshot: Option<StrixCoordinatorSnapshot> =
            if ctx.storage.exists(&layout.coord_path) {
                let b = ctx
                    .storage
                    .read_bytes_bounded(&layout.coord_path, ctx.limits.max_decompressed_bytes)?;
                Some(serde_json::from_slice(&b).map_err(|e| {
                    Error::codec(
                        "STRIX_COORD_JSON_ERR",
                        format!("invalid '{}': {e}", layout.coord_path.display()),
                    )
                })?)
            } else {
                None
            };

        let vulnerabilities_json: Option<Value> = if ctx.storage.exists(&layout.vulns_path) {
            let b = ctx
                .storage
                .read_bytes_bounded(&layout.vulns_path, ctx.limits.max_decompressed_bytes)?;
            Some(serde_json::from_slice(&b).map_err(|e| {
                Error::codec(
                    "STRIX_VULNS_JSON_ERR",
                    format!("invalid '{}': {e}", layout.vulns_path.display()),
                )
            })?)
        } else {
            None
        };

        let mut approval_history = Vec::new();
        let mut discovered_hash = run_meta.approval_history_path_hash.clone();
        if ctx.storage.exists(&layout.approval_dir)
            && let Ok(files) = ctx.storage.read_dir_entries(&layout.approval_dir)
        {
            for af in files {
                let Some(name) = af.file_name().and_then(|s| s.to_str()) else {
                    continue;
                };
                if !name.ends_with(".jsonl") {
                    continue;
                }
                if discovered_hash.is_none() {
                    discovered_hash = name.strip_suffix(".jsonl").map(str::to_owned);
                }
                let b = ctx
                    .storage
                    .read_bytes_bounded(&af, ctx.limits.max_decompressed_bytes)?;
                let text = String::from_utf8(b).map_err(|e| {
                    Error::codec("STRIX_APPROVAL_UTF8_ERR", format!("invalid UTF-8: {e}"))
                })?;
                for line in text.lines() {
                    if line.trim().is_empty() {
                        continue;
                    }
                    if let Ok(obj) = serde_json::from_str::<Map<String, Value>>(line) {
                        approval_history.push(obj);
                    }
                }
            }
        }

        let run_name = run_meta.run_name.or_else(|| {
            layout
                .run_dir
                .file_name()
                .and_then(|s| s.to_str())
                .map(str::to_owned)
        });

        let bundle = StrixNativeBundle {
            run_name,
            native_path: Some(layout.db_path.to_string_lossy().into_owned()),
            cwd: run_meta.cwd,
            user_instruction: run_meta.user_instruction,
            targets_info: run_meta.targets_info,
            coordinator_snapshot,
            agent_messages,
            approval_history,
            approval_history_path_hash: discovered_hash,
            vulnerabilities_json,
            destructive_compaction_count: run_meta.destructive_compaction_count,
        };
        decode_strix(&bundle, &ctx.limits)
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
        let encoded = encode_strix(session, &lower_opts, &ctx.registry, &ctx.limits)?;
        let bundle = encoded.native;
        let layout = resolve_strix_layout(target);

        let mut sidecars = Vec::new();
        let run_meta = StrixRunMetaSidecar {
            run_name: bundle.run_name.clone(),
            cwd: bundle.cwd.clone(),
            user_instruction: bundle.user_instruction.clone(),
            targets_info: bundle.targets_info.clone(),
            approval_history_path_hash: bundle.approval_history_path_hash.clone(),
            destructive_compaction_count: bundle.destructive_compaction_count,
        };
        let meta_bytes = serde_json::to_vec_pretty(&run_meta)
            .map_err(|e| Error::codec("STRIX_META_ENCODE_ERR", e.to_string()))?;
        sidecars.push((layout.run_meta_path, meta_bytes));

        if let Some(snap) = &bundle.coordinator_snapshot {
            let bytes = serde_json::to_vec_pretty(snap)
                .map_err(|e| Error::codec("STRIX_COORD_ENCODE_ERR", e.to_string()))?;
            sidecars.push((layout.coord_path, bytes));
        }

        if let Some(vulns) = &bundle.vulnerabilities_json {
            let bytes = serde_json::to_vec_pretty(vulns)
                .map_err(|e| Error::codec("STRIX_VULNS_ENCODE_ERR", e.to_string()))?;
            sidecars.push((layout.vulns_path, bytes));
        }

        if !bundle.approval_history.is_empty() {
            let hash = bundle
                .approval_history_path_hash
                .clone()
                .unwrap_or_else(|| "default".to_owned());
            let mut lines = Vec::with_capacity(bundle.approval_history.len());
            for row in &bundle.approval_history {
                lines.push(
                    serde_json::to_string(row)
                        .map_err(|e| Error::codec("STRIX_APPROVAL_ENCODE_ERR", e.to_string()))?,
                );
            }
            sidecars.push((
                layout.approval_dir.join(format!("{hash}.jsonl")),
                format!("{}\n", lines.join("\n")).into_bytes(),
            ));
        }

        let messages = bundle.agent_messages;
        let watermark_seq = session.entries.last().map(|e| e.base().seq);
        commit_sqlite_and_sidecars(
            &session.session.id,
            &self.harness(),
            watermark_seq,
            &layout.db_path,
            &sidecars,
            opts,
            encoded.fidelity_report,
            ctx,
            move |tx| {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS agent_messages (
                        id INTEGER PRIMARY KEY,
                        agent_id TEXT NOT NULL,
                        seq INTEGER NOT NULL,
                        role TEXT NOT NULL,
                        content_json TEXT NOT NULL,
                        timestamp TEXT,
                        native_type TEXT,
                        raw_json TEXT
                    );",
                )
                .map_err(|e| map_sqlite_error(e, "create agent_messages table"))?;
                tx.execute("DELETE FROM agent_messages", [])
                    .map_err(|e| map_sqlite_error(e, "clear agent_messages"))?;
                let mut stmt = tx
                    .prepare(
                        "INSERT INTO agent_messages (id, agent_id, seq, role, content_json, timestamp, native_type, raw_json)
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                    )
                    .map_err(|e| map_sqlite_error(e, "prepare insert agent_messages"))?;
                for row in &messages {
                    let content_json = serde_json::to_string(&row.content)
                        .map_err(|e| Error::codec("STRIX_ROW_ENCODE_ERR", e.to_string()))?;
                    let raw_json = match &row.raw {
                        Some(r) => Some(
                            serde_json::to_string(r)
                                .map_err(|e| Error::codec("STRIX_ROW_ENCODE_ERR", e.to_string()))?,
                        ),
                        None => None,
                    };
                    stmt.execute(rusqlite::params![
                        row.id,
                        row.agent_id,
                        i64::try_from(row.seq).unwrap_or(i64::MAX),
                        row.role,
                        content_json,
                        row.timestamp,
                        row.native_type,
                        raw_json,
                    ])
                    .map_err(|e| map_sqlite_error(e, "insert agent_messages"))?;
                }
                Ok(())
            },
        )
    }
}
