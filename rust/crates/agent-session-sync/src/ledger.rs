//! Durable JSON persistence for the Bidirectional [`ProjectionLedger`].

use agent_session_core::{ProjectionLedger, ProjectionRecord};
use agent_session_schema::{Error, ErrorKind, ResourceLimits, check_json_limits};
use agent_session_store::{StoragePort, sha256_bytes_hex};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

const LEDGER_FORMAT_VERSION: &str = "1.0.0";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct PersistedLedgerFile {
    version: String,
    session_id: String,
    records: Vec<ProjectionRecord>,
}

/// Persists [`ProjectionLedger`] mappings atomically per `session_id` under `<state_root>/ledgers/`.
#[derive(Clone)]
pub struct PersistentLedgerStore {
    state_root: PathBuf,
    storage: Arc<dyn StoragePort>,
    limits: ResourceLimits,
}

impl std::fmt::Debug for PersistentLedgerStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentLedgerStore")
            .field("state_root", &self.state_root)
            .finish()
    }
}

impl PersistentLedgerStore {
    /// Creates a ledger store backed by `storage` under `state_root`.
    #[must_use]
    pub fn new(
        state_root: impl Into<PathBuf>,
        storage: Arc<dyn StoragePort>,
        limits: ResourceLimits,
    ) -> Self {
        Self {
            state_root: state_root.into(),
            storage,
            limits,
        }
    }

    /// Returns the deterministic path storing `session_id`'s projection ledger JSON.
    #[must_use]
    pub fn ledger_path(&self, session_id: &str) -> PathBuf {
        let digest = sha256_bytes_hex(session_id.as_bytes());
        self.state_root
            .join("ledgers")
            .join(format!("{digest}.json"))
    }

    /// Loads `session_id`'s persisted [`ProjectionLedger`], or returns an empty ledger if absent.
    pub fn load(&self, session_id: &str) -> Result<ProjectionLedger, Error> {
        let path = self.ledger_path(session_id);
        if !self.storage.exists(&path) {
            return Ok(ProjectionLedger::new());
        }
        let bytes = self
            .storage
            .read_bytes_bounded(&path, self.limits.max_decompressed_bytes)?;
        let val: Value = serde_json::from_slice(&bytes).map_err(|err| {
            Error::codec(
                "LEDGER_INVALID_JSON",
                format!("corrupt projection ledger '{}': {err}", path.display()),
            )
        })?;
        check_json_limits(&val, &self.limits)?;
        let parsed: PersistedLedgerFile = serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "LEDGER_SCHEMA_INVALID",
                format!(
                    "projection ledger '{}' schema mismatch: {err}",
                    path.display()
                ),
            )
        })?;
        if parsed.session_id != session_id {
            return Err(Error::integrity(
                "LEDGER_SESSION_ID_MISMATCH",
                format!(
                    "projection ledger '{}' belongs to '{}', expected '{session_id}'",
                    path.display(),
                    parsed.session_id
                ),
            ));
        }
        Ok(ProjectionLedger::from_records(parsed.records))
    }

    /// Atomically persists `ledger` for `session_id`, returning the ledger file path.
    pub fn save(&self, session_id: &str, ledger: &ProjectionLedger) -> Result<PathBuf, Error> {
        let path = self.ledger_path(session_id);
        if let Some(parent) = path.parent() {
            self.storage.create_dir_all(parent)?;
        }
        let payload = PersistedLedgerFile {
            version: LEDGER_FORMAT_VERSION.to_owned(),
            session_id: session_id.to_owned(),
            records: ledger.records(),
        };
        let bytes = serde_json::to_vec_pretty(&payload).map_err(|err| {
            Error::new(
                ErrorKind::IoError,
                "LEDGER_SERIALIZE_ERROR",
                format!("failed serializing projection ledger: {err}"),
            )
        })?;
        self.storage.write_atomic(&path, &bytes)?;
        Ok(path)
    }

    /// Returns configured state root directory.
    #[must_use]
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }
}
