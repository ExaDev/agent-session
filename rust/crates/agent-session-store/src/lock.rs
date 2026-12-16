//! Exclusive OS advisory file locks keyed by SHA-256 of `(session_id, target_path)`.

use crate::atomic::sha256_bytes_hex;
use crate::ports::LockGuard;
use agent_session_schema::{Error, ErrorKind};
use fs2::FileExt;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// RAII handle holding an exclusive advisory lock via `fs2`.
pub struct AdvisoryLockGuard {
    file: File,
    lock_path: PathBuf,
}

impl LockGuard for AdvisoryLockGuard {}

impl AdvisoryLockGuard {
    /// Path to the backing `.lock` file under `<state_root>/locks/`.
    #[must_use]
    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }
}

impl Drop for AdvisoryLockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

/// Acquires an exclusive advisory file lock under `<locks_dir>/<sha256(session_id, target)>.lock`
/// retrying cleanly up to `max_wait` before returning [`ErrorKind::LockContentionDeferred`].
pub fn acquire_advisory_lock(
    locks_dir: &Path,
    session_id: &str,
    target_path: &Path,
    max_wait: Duration,
) -> Result<AdvisoryLockGuard, Error> {
    fs::create_dir_all(locks_dir).map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "LOCK_DIR_CREATE_FAILED",
            format!(
                "failed creating locks directory '{}': {err}",
                locks_dir.display()
            ),
        )
    })?;
    let digest = sha256_bytes_hex(format!("{session_id}\0{}", target_path.display()).as_bytes());
    let lock_path = locks_dir.join(format!("{digest}.lock"));
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)
        .map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "LOCK_FILE_OPEN_FAILED",
                format!("failed opening lock file '{}': {err}", lock_path.display()),
            )
        })?;

    let deadline = Instant::now() + max_wait;
    let poll_interval = Duration::from_millis(10);
    loop {
        match file.try_lock_exclusive() {
            Ok(()) => {
                return Ok(AdvisoryLockGuard { file, lock_path });
            }
            Err(err) => {
                let is_would_block = err.kind() == std::io::ErrorKind::WouldBlock
                    || err.raw_os_error() == Some(11)
                    || err.raw_os_error() == Some(35);
                if !is_would_block && max_wait.is_zero() {
                    return Err(Error::new(
                        ErrorKind::LockContentionDeferred,
                        "LOCK_CONTENTION_DEFERRED",
                        format!(
                            "lock busy on '{}' for session '{session_id}': {err}",
                            target_path.display()
                        ),
                    ));
                }
                if Instant::now() >= deadline {
                    return Err(Error::new(
                        ErrorKind::LockContentionDeferred,
                        "LOCK_CONTENTION_DEFERRED",
                        format!(
                            "timed out after {}ms acquiring lock on '{}' for session '{session_id}': {err}",
                            max_wait.as_millis(),
                            target_path.display()
                        ),
                    ));
                }
                thread::sleep(
                    poll_interval.min(deadline.saturating_duration_since(Instant::now())),
                );
            }
        }
    }
}
