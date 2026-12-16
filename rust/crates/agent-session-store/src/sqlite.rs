//! SQLite WAL-safe read-only snapshot connections and atomic `BEGIN IMMEDIATE` transactions.

use agent_session_schema::{Error, ErrorKind};
use rusqlite::{Connection, ErrorCode, OpenFlags, Transaction, TransactionBehavior};
use std::path::Path;
use std::time::Duration;

/// Converts a [`rusqlite::Error`] into an Agent Session [`Error`], mapping
/// `SQLITE_BUSY` and `SQLITE_LOCKED` to [`ErrorKind::LockContentionDeferred`].
#[must_use]
pub fn map_sqlite_error(err: rusqlite::Error, context: &str) -> Error {
    let is_locked = matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    );
    if is_locked {
        Error::new(
            ErrorKind::LockContentionDeferred,
            "SQLITE_LOCK_CONTENTION",
            format!("{context}: SQLite database locked/busy: {err}"),
        )
    } else {
        Error::new(
            ErrorKind::IoError,
            "SQLITE_IO_ERROR",
            format!("{context}: SQLite operation failed: {err}"),
        )
    }
}

/// Opens an existing SQLite database in read-only snapshot mode with `busy_timeout`
/// (failing with `IoError` if `db_path` does not exist so an empty file is never created).
pub fn open_readonly_wal_snapshot(
    db_path: &Path,
    busy_timeout: Duration,
) -> Result<Connection, Error> {
    if !db_path.exists() {
        return Err(Error::new(
            ErrorKind::IoError,
            "SQLITE_DB_NOT_FOUND",
            format!("SQLite database '{}' does not exist", db_path.display()),
        ));
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = Connection::open_with_flags(db_path, flags)
        .map_err(|err| map_sqlite_error(err, &format!("open readonly '{}'", db_path.display())))?;
    conn.busy_timeout(busy_timeout)
        .map_err(|err| map_sqlite_error(err, "set readonly busy_timeout"))?;
    Ok(conn)
}

/// Executes `f` inside a single SQLite `BEGIN IMMEDIATE` ACID transaction against `db_path`,
/// committing atomically on `Ok` and rolling back automatically on `Err` or SQL error.
pub fn with_write_transaction<F, T>(
    db_path: &Path,
    busy_timeout: Duration,
    f: F,
) -> Result<T, Error>
where
    F: FnOnce(&Transaction<'_>) -> Result<T, Error>,
{
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(db_path, flags).map_err(|err| {
        map_sqlite_error(err, &format!("open read-write '{}'", db_path.display()))
    })?;
    conn.busy_timeout(busy_timeout)
        .map_err(|err| map_sqlite_error(err, "set read-write busy_timeout"))?;
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|err| map_sqlite_error(err, "begin immediate transaction"))?;
    let outcome = f(&tx)?;
    tx.commit()
        .map_err(|err| map_sqlite_error(err, "commit SQLite transaction"))?;
    Ok(outcome)
}
