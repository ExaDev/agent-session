//! Structured error types and exit-code mappings for Agent Session.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Discriminated error categories mapping deterministically to CLI exit codes
/// and typed FFI error envelopes across Rust, Python, WASM, and N-API.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorKind {
    /// Schema, Draft 2020-12 `$dynamicRef`, two-pass manifest, or namespace validation failure (exit `2`).
    ValidationError,
    /// Native file, stream, or database read/write failure outside soft `IncompleteTail` (exit `1`).
    IoError,
    /// Active writer lock or write-in-progress forced sync deferral (exit `1` when sync budget exhausts).
    LockContentionDeferred,
    /// Concurrent linear divergence or strict policy conflict (exit `3`).
    ConflictError,
    /// Unresolvable extension declared with `required: true` (exit `3`).
    RequiredExtensionRefusal,
    /// Conversion or lowering produced `lossless == false` under strict lossless policy (exit `4`).
    StrictLosslessRefusal,
    /// Digest, `TunnelEnvelope` checksum, or unfinalized dirty-journal integrity mismatch (exit `3`).
    IntegrityMismatchError,
    /// Nesting depth, array length, frame byte size, or decompressed byte cap exceeded (exit `3`).
    ResourceLimitExceeded,
    /// Malformed wire or native syntax decoding/encoding failure (exit `2`).
    CodecError,
}

impl ErrorKind {
    /// Returns the deterministic CLI exit code specified in `ARCHITECTURE.md` Section 6.1.
    #[must_use]
    pub const fn exit_code(self) -> u8 {
        match self {
            Self::IoError | Self::LockContentionDeferred => 1,
            Self::ValidationError | Self::CodecError => 2,
            Self::ConflictError
            | Self::RequiredExtensionRefusal
            | Self::IntegrityMismatchError
            | Self::ResourceLimitExceeded => 3,
            Self::StrictLosslessRefusal => 4,
        }
    }
}

/// Structured error envelope emitted across all Agent Session engines and adapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Error {
    /// High-level error classification determining exit code and FFI exception class.
    pub kind: ErrorKind,
    /// Stable machine-readable error code.
    pub code: &'static str,
    /// Human-readable diagnostic message.
    pub message: String,
    /// Optional RFC 6901 JSON Pointer path where validation or codec processing failed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Whether callers can safely recover or retry (for example, `LockContentionDeferred`).
    pub recoverable: bool,
}

impl Error {
    /// Constructs a structured [`Error`].
    #[must_use]
    pub fn new(kind: ErrorKind, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            kind,
            code,
            message: message.into(),
            path: None,
            recoverable: matches!(kind, ErrorKind::LockContentionDeferred),
        }
    }

    /// Attaches an optional RFC 6901 JSON Pointer path to this error.
    #[must_use]
    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// Overrides recoverability metadata on this error.
    #[must_use]
    pub const fn with_recoverable(mut self, recoverable: bool) -> Self {
        self.recoverable = recoverable;
        self
    }

    /// Constructs a [`ErrorKind::ValidationError`].
    #[must_use]
    pub fn validation(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::ValidationError, code, message)
    }

    /// Constructs a [`ErrorKind::CodecError`].
    #[must_use]
    pub fn codec(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::CodecError, code, message)
    }

    /// Constructs a [`ErrorKind::IntegrityMismatchError`].
    #[must_use]
    pub fn integrity(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::IntegrityMismatchError, code, message)
    }

    /// Constructs a [`ErrorKind::ResourceLimitExceeded`].
    #[must_use]
    pub fn resource_limit(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::ResourceLimitExceeded, code, message)
    }

    /// Constructs a [`ErrorKind::RequiredExtensionRefusal`].
    #[must_use]
    pub fn required_extension(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::RequiredExtensionRefusal, code, message)
    }

    /// Constructs a [`ErrorKind::StrictLosslessRefusal`].
    #[must_use]
    pub fn strict_lossless(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::StrictLosslessRefusal, code, message)
    }

    /// Constructs a [`ErrorKind::ConflictError`].
    #[must_use]
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(ErrorKind::ConflictError, code, message)
    }

    /// Returns the deterministic CLI exit code for this error.
    #[must_use]
    pub const fn exit_code(&self) -> u8 {
        self.kind.exit_code()
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(
                f,
                "[{}] {} (at {}): {}",
                self.code,
                self.message,
                path,
                self.exit_code()
            ),
            None => write!(f, "[{}] {}", self.code, self.message),
        }
    }
}

impl std::error::Error for Error {}
