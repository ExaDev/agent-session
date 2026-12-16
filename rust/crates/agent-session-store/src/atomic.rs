//! Atomic file writes (`temp + sync + rename`), bounded reads, SHA-256 digests, and
//! size-capped `.jsonl.zst` compression/decompression.

use agent_session_schema::{Error, ErrorKind, ResourceLimits};
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Computes lowercase hex SHA-256 over raw byte slice `data`.
#[must_use]
pub fn sha256_bytes_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Reads an entire file up to `max_bytes`, failing with
/// [`ErrorKind::ResourceLimitExceeded`] if the file exceeds `max_bytes`.
pub fn read_file_bounded(path: &Path, max_bytes: usize) -> Result<Vec<u8>, Error> {
    let meta = fs::metadata(path).map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "FILE_STAT_FAILED",
            format!("failed reading metadata for '{}': {err}", path.display()),
        )
    })?;
    let declared_len = usize::try_from(meta.len()).unwrap_or(usize::MAX);
    if declared_len > max_bytes {
        return Err(Error::resource_limit(
            "MAX_READ_BYTES_EXCEEDED",
            format!(
                "file '{}' size ({} bytes) exceeds limit ({max_bytes} bytes)",
                path.display(),
                meta.len()
            ),
        ));
    }

    let file = File::open(path).map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "FILE_OPEN_FAILED",
            format!("failed opening '{}': {err}", path.display()),
        )
    })?;
    let cap = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut out = Vec::with_capacity(declared_len.min(max_bytes));
    file.take(cap).read_to_end(&mut out).map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "FILE_READ_FAILED",
            format!("failed reading '{}': {err}", path.display()),
        )
    })?;
    if out.len() > max_bytes {
        return Err(Error::resource_limit(
            "MAX_READ_BYTES_EXCEEDED",
            format!(
                "file '{}' exceeded byte cap ({max_bytes} bytes) while reading",
                path.display()
            ),
        ));
    }
    Ok(out)
}

/// Streams and inflates a `.zst` compressed file strictly capped at
/// [`ResourceLimits::max_decompressed_bytes`], preventing decompression bombs.
pub fn read_zstd_bounded(path: &Path, limits: &ResourceLimits) -> Result<Vec<u8>, Error> {
    let file = File::open(path).map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "ZSTD_OPEN_FAILED",
            format!("failed opening compressed file '{}': {err}", path.display()),
        )
    })?;
    let decoder = zstd::stream::read::Decoder::new(file).map_err(|err| {
        Error::codec(
            "ZSTD_DECODER_INIT_FAILED",
            format!("invalid zstd stream in '{}': {err}", path.display()),
        )
    })?;
    let cap = u64::try_from(limits.max_decompressed_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    let mut out = Vec::new();
    decoder.take(cap).read_to_end(&mut out).map_err(|err| {
        Error::codec(
            "ZSTD_DECODE_FAILED",
            format!("failed decompressing '{}': {err}", path.display()),
        )
    })?;
    if out.len() > limits.max_decompressed_bytes {
        return Err(Error::resource_limit(
            "MAX_DECOMPRESSED_BYTES_EXCEEDED",
            format!(
                "decompressed payload of '{}' exceeded max_decompressed_bytes ({} bytes)",
                path.display(),
                limits.max_decompressed_bytes
            ),
        ));
    }
    Ok(out)
}

/// Compresses `raw` bytes using standard Zstandard framing.
pub fn compress_zstd(raw: &[u8], level: i32) -> Result<Vec<u8>, Error> {
    zstd::stream::encode_all(raw, level).map_err(|err| {
        Error::codec(
            "ZSTD_ENCODE_FAILED",
            format!("failed compressing payload with zstd: {err}"),
        )
    })
}

fn unique_temp_path(target: &Path) -> Result<PathBuf, Error> {
    let parent = target.parent().ok_or_else(|| {
        Error::new(
            ErrorKind::IoError,
            "MISSING_PARENT_DIR",
            format!("target path '{}' has no parent directory", target.display()),
        )
    })?;
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("target");
    let pid = std::process::id();
    let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(".{file_name}.{pid}.{seq}.tmp")))
}

/// Atomically writes `bytes` to `target` using a sibling temporary file, `flush`,
/// `sync_all()`, and `rename()` (with parent directory sync on Unix), cleaning up the
/// temporary file on failure.
pub fn write_atomic(target: &Path, bytes: &[u8]) -> Result<(), Error> {
    let parent = target.parent().ok_or_else(|| {
        Error::new(
            ErrorKind::IoError,
            "MISSING_PARENT_DIR",
            format!("target path '{}' has no parent directory", target.display()),
        )
    })?;
    fs::create_dir_all(parent).map_err(|err| {
        Error::new(
            ErrorKind::IoError,
            "CREATE_DIR_FAILED",
            format!("failed creating directory '{}': {err}", parent.display()),
        )
    })?;

    let tmp_path = unique_temp_path(target)?;
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut tmp_file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        tmp_file.write_all(bytes)?;
        tmp_file.flush()?;
        tmp_file.sync_all()?;
        drop(tmp_file);
        fs::rename(&tmp_path, target)?;
        #[cfg(unix)]
        if let Ok(dir) = File::open(parent) {
            let _ = dir.sync_all();
        }
        Ok(())
    })();

    if let Err(err) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(Error::new(
            ErrorKind::IoError,
            "ATOMIC_WRITE_FAILED",
            format!("failed atomic write to '{}': {err}", target.display()),
        ));
    }
    Ok(())
}
