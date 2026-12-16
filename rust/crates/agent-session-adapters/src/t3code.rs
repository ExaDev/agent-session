//! Native T3 Code (`t3code`) SQLite WAL transactional adapter (`~/.t3/userdata/statev2.sqlite`)
//! supporting `_provider_threads`, `orchestration_v2_*` projection/event tables, and
//! `checkpoint_diff_blobs`.

use crate::traits::{
    AdapterContext, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter, DiscoveredSession,
    collect_live_files_recursive, commit_sqlite_and_sidecars,
};
use agent_session_codecs::{CodecDecodeOutput, T3CodeNativeBundle, decode_t3code, encode_t3code};
use agent_session_schema::{AgentSession, BuiltinHarness, Error, ErrorKind, HarnessName};
use agent_session_store::{map_sqlite_error, open_readonly_wal_snapshot};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Native SQLite WAL adapter for T3 Code orchestration stores (`statev2.sqlite`).
#[derive(Debug, Clone, Default)]
pub struct T3CodeAdapter;

fn has_table(conn: &rusqlite::Connection, table: &str) -> Result<bool, Error> {
    let mut stmt = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1")
        .map_err(|e| map_sqlite_error(e, "check sqlite table existence"))?;
    let mut rows = stmt
        .query([table])
        .map_err(|e| map_sqlite_error(e, "query sqlite_master"))?;
    rows.next()
        .map(|opt| opt.is_some())
        .map_err(|e| map_sqlite_error(e, "step sqlite_master"))
}

fn read_json_rows(
    conn: &rusqlite::Connection,
    table: &str,
) -> Result<Vec<Map<String, Value>>, Error> {
    if !has_table(conn, table)? {
        return Ok(Vec::new());
    }
    let sql = format!("SELECT row_json FROM {table} ORDER BY idx ASC");
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| map_sqlite_error(e, &format!("prepare select from {table}")))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| map_sqlite_error(e, &format!("query {table}")))?;
    let mut out = Vec::new();
    while let Some(row) = rows
        .next()
        .map_err(|e| map_sqlite_error(e, &format!("iterate {table}")))?
    {
        let raw: String = row
            .get(0)
            .map_err(|e| map_sqlite_error(e, &format!("read row_json from {table}")))?;
        let obj: Map<String, Value> = serde_json::from_str(&raw).map_err(|err| {
            Error::codec(
                "T3_ROW_JSON_PARSE_ERROR",
                format!("invalid JSON in {table}: {err}"),
            )
        })?;
        out.push(obj);
    }
    Ok(out)
}

fn write_json_rows(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    rows: &[Map<String, Value>],
) -> Result<(), Error> {
    let create_sql = format!(
        "CREATE TABLE IF NOT EXISTS {table} (idx INTEGER PRIMARY KEY, row_json TEXT NOT NULL)"
    );
    tx.execute(&create_sql, [])
        .map_err(|e| map_sqlite_error(e, &format!("create table {table}")))?;
    let del_sql = format!("DELETE FROM {table}");
    tx.execute(&del_sql, [])
        .map_err(|e| map_sqlite_error(e, &format!("clear table {table}")))?;
    let ins_sql = format!("INSERT INTO {table} (idx, row_json) VALUES (?1, ?2)");
    let mut stmt = tx
        .prepare(&ins_sql)
        .map_err(|e| map_sqlite_error(e, &format!("prepare insert {table}")))?;
    for (idx, row) in rows.iter().enumerate() {
        let json_str = serde_json::to_string(row)
            .map_err(|err| Error::codec("T3_ROW_ENCODE_ERR", err.to_string()))?;
        stmt.execute(rusqlite::params![
            i64::try_from(idx).unwrap_or(i64::MAX),
            json_str
        ])
        .map_err(|e| map_sqlite_error(e, &format!("insert {table}")))?;
    }
    Ok(())
}

fn parse_optional_json<T: serde::de::DeserializeOwned>(
    raw: Option<String>,
    ctx_name: &str,
) -> Result<Option<T>, Error> {
    match raw {
        Some(s) if !s.trim().is_empty() => serde_json::from_str::<T>(&s)
            .map(Some)
            .map_err(|e| Error::codec("T3_META_JSON_PARSE_ERR", format!("{ctx_name}: {e}"))),
        _ => Ok(None),
    }
}

impl CustomAdapter for T3CodeAdapter {
    fn harness(&self) -> HarnessName {
        HarnessName::Builtin(BuiltinHarness::T3Code)
    }

    fn discover(
        &self,
        roots: &[PathBuf],
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let search_roots = if roots.is_empty() {
            std::env::var_os("HOME")
                .map(|h| vec![PathBuf::from(h).join(".t3").join("userdata")])
                .unwrap_or_default()
        } else {
            roots.to_vec()
        };

        let files = collect_live_files_recursive(&search_roots, &*ctx.storage)?;
        let mut discovered = Vec::new();
        for path in files {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !name.ends_with(".sqlite") && !name.ends_with(".db") {
                continue;
            }
            let meta = ctx.storage.metadata_len_mtime(&path).ok();
            let thread_id = open_readonly_wal_snapshot(&path, Duration::from_millis(50))
                .ok()
                .and_then(|conn| {
                    has_table(&conn, "t3_thread_meta")
                        .ok()
                        .filter(|&b| b)
                        .and_then(|_| {
                            conn.query_row(
                                "SELECT thread_id FROM t3_thread_meta LIMIT 1",
                                [],
                                |r| r.get::<_, String>(0),
                            )
                            .ok()
                        })
                })
                .unwrap_or_else(|| {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("statev2")
                        .to_owned()
                });
            discovered.push(DiscoveredSession {
                harness: self.harness(),
                native_session_id: thread_id,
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
        let conn = open_readonly_wal_snapshot(target, Duration::from_millis(250))?;
        let mut bundle = T3CodeNativeBundle {
            native_path: Some(target.to_string_lossy().into_owned()),
            ..Default::default()
        };

        if has_table(&conn, "t3_thread_meta")? {
            let mut stmt = conn
                .prepare(
                    "SELECT thread_id, title, cwd, harness_version, db_schema_version, project_id,
                     fork_run_ids_json, workspace_git_json, runs_json, run_attempts_json,
                     nodes_json, command_receipts_json, effect_outbox_json,
                     projection_metadata_json, context_handoffs_json, context_transfers_json
                     FROM t3_thread_meta LIMIT 1",
                )
                .map_err(|e| map_sqlite_error(e, "prepare select t3_thread_meta"))?;
            let meta_res = stmt.query_row([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                    r.get::<_, Option<String>>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, Option<String>>(11)?,
                    r.get::<_, Option<String>>(12)?,
                    r.get::<_, Option<String>>(13)?,
                    r.get::<_, Option<String>>(14)?,
                    r.get::<_, Option<String>>(15)?,
                ))
            });
            match meta_res {
                Ok(m) => {
                    bundle.thread_id = Some(m.0);
                    bundle.title = m.1;
                    bundle.cwd = m.2;
                    bundle.harness_version = m.3;
                    bundle.db_schema_version = m.4.and_then(|v| u64::try_from(v).ok());
                    bundle.project_id = m.5;
                    bundle.fork_run_ids =
                        parse_optional_json(m.6, "fork_run_ids")?.unwrap_or_default();
                    bundle.workspace_git = parse_optional_json(m.7, "workspace_git")?;
                    bundle.runs = parse_optional_json(m.8, "runs")?.unwrap_or_default();
                    bundle.run_attempts =
                        parse_optional_json(m.9, "run_attempts")?.unwrap_or_default();
                    bundle.nodes = parse_optional_json(m.10, "nodes")?.unwrap_or_default();
                    bundle.command_receipts =
                        parse_optional_json(m.11, "command_receipts")?.unwrap_or_default();
                    bundle.effect_outbox =
                        parse_optional_json(m.12, "effect_outbox")?.unwrap_or_default();
                    bundle.projection_metadata =
                        parse_optional_json(m.13, "projection_metadata")?.unwrap_or_default();
                    bundle.context_handoffs =
                        parse_optional_json(m.14, "context_handoffs")?.unwrap_or_default();
                    bundle.context_transfers =
                        parse_optional_json(m.15, "context_transfers")?.unwrap_or_default();
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(e) => return Err(map_sqlite_error(e, "read t3_thread_meta")),
            }
        }

        bundle.provider_threads = read_json_rows(&conn, "_provider_threads")?;
        bundle.messages = read_json_rows(&conn, "orchestration_v2_projection_messages")?;
        bundle.plans = read_json_rows(&conn, "orchestration_v2_projection_plans")?;
        bundle.turn_items = read_json_rows(&conn, "orchestration_v2_projection_turn_items")?;
        bundle.checkpoint_diff_blobs = read_json_rows(&conn, "checkpoint_diff_blobs")?;
        bundle.events = read_json_rows(&conn, "orchestration_v2_events")?;

        decode_t3code(&bundle, &ctx.limits)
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
        let encoded = encode_t3code(session, &lower_opts, &ctx.registry, &ctx.limits)?;
        let bundle = encoded.native;

        let to_opt_json = |val: &Value| -> Result<String, Error> {
            serde_json::to_string(val)
                .map_err(|e| Error::codec("T3_META_ENCODE_ERR", e.to_string()))
        };

        let fork_run_ids_json = to_opt_json(
            &serde_json::to_value(&bundle.fork_run_ids)
                .map_err(|e| Error::new(ErrorKind::CodecError, "T3_SER_ERR", e.to_string()))?,
        )?;
        let workspace_git_json = match &bundle.workspace_git {
            Some(g) => Some(
                serde_json::to_string(g)
                    .map_err(|e| Error::codec("T3_GIT_ENCODE_ERR", e.to_string()))?,
            ),
            None => None,
        };
        let runs_json = serde_json::to_string(&bundle.runs)
            .map_err(|e| Error::codec("T3_RUNS_ENCODE_ERR", e.to_string()))?;
        let run_attempts_json = serde_json::to_string(&bundle.run_attempts)
            .map_err(|e| Error::codec("T3_ATTEMPTS_ENCODE_ERR", e.to_string()))?;
        let nodes_json = serde_json::to_string(&bundle.nodes)
            .map_err(|e| Error::codec("T3_NODES_ENCODE_ERR", e.to_string()))?;
        let command_receipts_json = serde_json::to_string(&bundle.command_receipts)
            .map_err(|e| Error::codec("T3_CMD_ENCODE_ERR", e.to_string()))?;
        let effect_outbox_json = serde_json::to_string(&bundle.effect_outbox)
            .map_err(|e| Error::codec("T3_OUTBOX_ENCODE_ERR", e.to_string()))?;
        let projection_metadata_json = serde_json::to_string(&bundle.projection_metadata)
            .map_err(|e| Error::codec("T3_PROJ_ENCODE_ERR", e.to_string()))?;
        let context_handoffs_json = serde_json::to_string(&bundle.context_handoffs)
            .map_err(|e| Error::codec("T3_HOFF_ENCODE_ERR", e.to_string()))?;
        let context_transfers_json = serde_json::to_string(&bundle.context_transfers)
            .map_err(|e| Error::codec("T3_XFER_ENCODE_ERR", e.to_string()))?;

        let watermark_seq = session.entries.last().map(|e| e.base().seq);
        commit_sqlite_and_sidecars(
            &session.session.id,
            &self.harness(),
            watermark_seq,
            target,
            &[],
            opts,
            encoded.fidelity_report,
            ctx,
            move |tx| {
                tx.execute_batch(
                    "CREATE TABLE IF NOT EXISTS t3_thread_meta (
                        thread_id TEXT PRIMARY KEY,
                        title TEXT,
                        cwd TEXT,
                        harness_version TEXT,
                        db_schema_version INTEGER,
                        project_id TEXT,
                        fork_run_ids_json TEXT,
                        workspace_git_json TEXT,
                        runs_json TEXT,
                        run_attempts_json TEXT,
                        nodes_json TEXT,
                        command_receipts_json TEXT,
                        effect_outbox_json TEXT,
                        projection_metadata_json TEXT,
                        context_handoffs_json TEXT,
                        context_transfers_json TEXT
                    );",
                )
                .map_err(|e| map_sqlite_error(e, "create t3_thread_meta"))?;
                tx.execute("DELETE FROM t3_thread_meta", [])
                    .map_err(|e| map_sqlite_error(e, "clear t3_thread_meta"))?;
                tx.execute(
                    "INSERT INTO t3_thread_meta (
                        thread_id, title, cwd, harness_version, db_schema_version, project_id,
                        fork_run_ids_json, workspace_git_json, runs_json, run_attempts_json,
                        nodes_json, command_receipts_json, effect_outbox_json,
                        projection_metadata_json, context_handoffs_json, context_transfers_json
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    rusqlite::params![
                        bundle.thread_id.as_deref().unwrap_or("thr_unknown"),
                        bundle.title,
                        bundle.cwd,
                        bundle.harness_version,
                        bundle.db_schema_version.and_then(|v| i64::try_from(v).ok()),
                        bundle.project_id,
                        fork_run_ids_json,
                        workspace_git_json,
                        runs_json,
                        run_attempts_json,
                        nodes_json,
                        command_receipts_json,
                        effect_outbox_json,
                        projection_metadata_json,
                        context_handoffs_json,
                        context_transfers_json,
                    ],
                )
                .map_err(|e| map_sqlite_error(e, "insert t3_thread_meta"))?;

                write_json_rows(tx, "_provider_threads", &bundle.provider_threads)?;
                write_json_rows(tx, "orchestration_v2_projection_messages", &bundle.messages)?;
                write_json_rows(tx, "orchestration_v2_projection_plans", &bundle.plans)?;
                write_json_rows(
                    tx,
                    "orchestration_v2_projection_turn_items",
                    &bundle.turn_items,
                )?;
                write_json_rows(tx, "checkpoint_diff_blobs", &bundle.checkpoint_diff_blobs)?;
                write_json_rows(tx, "orchestration_v2_events", &bundle.events)?;
                Ok(())
            },
        )
    }
}
