//! Native Kilo Code (`kilo`) V1+V2 SQLite WAL transactional adapter (`kilo.db`) covering
//! V1 `message` / `part` tables, V2 `event` / `todo` / context-epoch tables, and `revert_state`.

use crate::traits::{
    AdapterContext, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter, DiscoveredSession,
    collect_live_files_recursive, commit_sqlite_and_sidecars,
};
use agent_session_codecs::{CodecDecodeOutput, KiloNativeBundle, decode_kilo, encode_kilo};
use agent_session_schema::{AgentSession, BuiltinHarness, Error, HarnessName};
use agent_session_store::{map_sqlite_error, open_readonly_wal_snapshot};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Native SQLite WAL adapter for Kilo Code V1+V2 databases (`kilo.db`).
#[derive(Debug, Clone, Default)]
pub struct KiloAdapter;

fn has_table(conn: &rusqlite::Connection, table: &str) -> Result<bool, Error> {
    let mut stmt = conn
        .prepare("SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1")
        .map_err(|e| map_sqlite_error(e, "check kilo sqlite table"))?;
    let mut rows = stmt
        .query([table])
        .map_err(|e| map_sqlite_error(e, "query sqlite_master"))?;
    rows.next()
        .map(|opt| opt.is_some())
        .map_err(|e| map_sqlite_error(e, "step sqlite_master"))
}

fn read_json_table(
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
        let obj: Map<String, Value> = serde_json::from_str(&raw).map_err(|e| {
            Error::codec("KILO_ROW_JSON_ERR", format!("invalid JSON in {table}: {e}"))
        })?;
        out.push(obj);
    }
    Ok(out)
}

fn write_json_table(
    tx: &rusqlite::Transaction<'_>,
    table: &str,
    rows: &[Map<String, Value>],
) -> Result<(), Error> {
    let create_sql = format!(
        "CREATE TABLE IF NOT EXISTS {table} (idx INTEGER PRIMARY KEY, row_json TEXT NOT NULL)"
    );
    tx.execute(&create_sql, [])
        .map_err(|e| map_sqlite_error(e, &format!("create kilo table {table}")))?;
    let del_sql = format!("DELETE FROM {table}");
    tx.execute(&del_sql, [])
        .map_err(|e| map_sqlite_error(e, &format!("clear kilo table {table}")))?;
    let ins_sql = format!("INSERT INTO {table} (idx, row_json) VALUES (?1, ?2)");
    let mut stmt = tx
        .prepare(&ins_sql)
        .map_err(|e| map_sqlite_error(e, &format!("prepare insert {table}")))?;
    for (idx, row) in rows.iter().enumerate() {
        let json_str = serde_json::to_string(row)
            .map_err(|e| Error::codec("KILO_ROW_ENCODE_ERR", e.to_string()))?;
        stmt.execute(rusqlite::params![
            i64::try_from(idx).unwrap_or(i64::MAX),
            json_str
        ])
        .map_err(|e| map_sqlite_error(e, &format!("insert {table}")))?;
    }
    Ok(())
}

fn parse_opt_json<T: serde::de::DeserializeOwned>(
    raw: Option<String>,
    label: &str,
) -> Result<Option<T>, Error> {
    match raw {
        Some(s) if !s.trim().is_empty() => serde_json::from_str::<T>(&s)
            .map(Some)
            .map_err(|e| Error::codec("KILO_META_PARSE_ERR", format!("{label}: {e}"))),
        _ => Ok(None),
    }
}

impl CustomAdapter for KiloAdapter {
    fn harness(&self) -> HarnessName {
        HarnessName::Builtin(BuiltinHarness::Kilo)
    }

    fn discover(
        &self,
        roots: &[PathBuf],
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let search_roots = if roots.is_empty() {
            std::env::var_os("HOME")
                .map(|h| vec![PathBuf::from(h).join(".local/share/kilo")])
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
            if !name.ends_with(".db") && !name.ends_with(".sqlite") {
                continue;
            }
            let meta = ctx.storage.metadata_len_mtime(&path).ok();
            let sid = open_readonly_wal_snapshot(&path, Duration::from_millis(50))
                .ok()
                .and_then(|conn| {
                    has_table(&conn, "session_meta")
                        .ok()
                        .filter(|&b| b)
                        .and_then(|_| {
                            conn.query_row("SELECT session_id FROM session_meta LIMIT 1", [], |r| {
                                r.get::<_, String>(0)
                            })
                            .ok()
                        })
                })
                .unwrap_or_else(|| {
                    path.file_stem()
                        .and_then(|s| s.to_str())
                        .unwrap_or("kilo")
                        .to_owned()
                });
            discovered.push(DiscoveredSession {
                harness: self.harness(),
                native_session_id: sid,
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
        let mut bundle = KiloNativeBundle {
            native_path: Some(target.to_string_lossy().into_owned()),
            ..Default::default()
        };

        if has_table(&conn, "session_meta")? {
            let mut stmt = conn
                .prepare(
                    "SELECT session_id, db_channel, cwd, project_record_json,
                     v2_context_epoch_json, revert_state_json, pending_inputs_json,
                     event_sequence_json, legacy_source_format
                     FROM session_meta LIMIT 1",
                )
                .map_err(|e| map_sqlite_error(e, "prepare select kilo session_meta"))?;
            match stmt.query_row([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                    r.get::<_, Option<String>>(6)?,
                    r.get::<_, Option<String>>(7)?,
                    r.get::<_, Option<String>>(8)?,
                ))
            }) {
                Ok(m) => {
                    bundle.native_session_id = Some(m.0);
                    bundle.db_channel = m.1;
                    bundle.cwd = m.2;
                    bundle.project_record = parse_opt_json(m.3, "project_record")?;
                    bundle.v2_context_epoch = parse_opt_json(m.4, "v2_context_epoch")?;
                    bundle.revert_state = parse_opt_json(m.5, "revert_state")?;
                    bundle.pending_inputs =
                        parse_opt_json(m.6, "pending_inputs")?.unwrap_or_default();
                    bundle.event_sequence = parse_opt_json(m.7, "event_sequence")?;
                    bundle.legacy_source_format = m.8;
                }
                Err(rusqlite::Error::QueryReturnedNoRows) => {}
                Err(e) => return Err(map_sqlite_error(e, "read kilo session_meta")),
            }
        }

        bundle.v1_messages = read_json_table(&conn, "message")?;
        bundle.v1_parts = read_json_table(&conn, "part")?;
        bundle.v2_events = read_json_table(&conn, "event")?;
        bundle.todos = read_json_table(&conn, "todo")?;

        decode_kilo(&bundle, &ctx.limits)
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
        let encoded = encode_kilo(session, &lower_opts, &ctx.registry, &ctx.limits)?;
        let bundle = encoded.native;

        let project_record_json = bundle
            .project_record
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| Error::codec("KILO_PROJ_ENCODE_ERR", e.to_string()))?;
        let v2_context_epoch_json = bundle
            .v2_context_epoch
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| Error::codec("KILO_EPOCH_ENCODE_ERR", e.to_string()))?;
        let revert_state_json = bundle
            .revert_state
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| Error::codec("KILO_REVERT_ENCODE_ERR", e.to_string()))?;
        let pending_inputs_json = serde_json::to_string(&bundle.pending_inputs)
            .map_err(|e| Error::codec("KILO_PENDING_ENCODE_ERR", e.to_string()))?;
        let event_sequence_json = bundle
            .event_sequence
            .as_ref()
            .map(serde_json::to_string)
            .transpose()
            .map_err(|e| Error::codec("KILO_SEQ_ENCODE_ERR", e.to_string()))?;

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
                    "CREATE TABLE IF NOT EXISTS session_meta (
                        session_id TEXT PRIMARY KEY,
                        db_channel TEXT,
                        cwd TEXT,
                        project_record_json TEXT,
                        v2_context_epoch_json TEXT,
                        revert_state_json TEXT,
                        pending_inputs_json TEXT,
                        event_sequence_json TEXT,
                        legacy_source_format TEXT
                    );",
                )
                .map_err(|e| map_sqlite_error(e, "create kilo session_meta"))?;
                tx.execute("DELETE FROM session_meta", [])
                    .map_err(|e| map_sqlite_error(e, "clear kilo session_meta"))?;
                tx.execute(
                    "INSERT INTO session_meta (
                        session_id, db_channel, cwd, project_record_json,
                        v2_context_epoch_json, revert_state_json, pending_inputs_json,
                        event_sequence_json, legacy_source_format
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    rusqlite::params![
                        bundle
                            .native_session_id
                            .as_deref()
                            .unwrap_or("kilo-unknown"),
                        bundle.db_channel,
                        bundle.cwd,
                        project_record_json,
                        v2_context_epoch_json,
                        revert_state_json,
                        pending_inputs_json,
                        event_sequence_json,
                        bundle.legacy_source_format,
                    ],
                )
                .map_err(|e| map_sqlite_error(e, "insert kilo session_meta"))?;

                write_json_table(tx, "message", &bundle.v1_messages)?;
                write_json_table(tx, "part", &bundle.v1_parts)?;
                write_json_table(tx, "event", &bundle.v2_events)?;
                write_json_table(tx, "todo", &bundle.todos)?;
                Ok(())
            },
        )
    }
}
