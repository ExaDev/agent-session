//! Pure-Rust PyO3 (`abi3-py311`) extension module exposing Profile A ([`PortableEngine`],
//! [`StreamFrameReader`]) and Profile B ([`Engine`], [`WatchEventIterator`]) alongside typed
//! [`AgentSessionError`] subclasses matching every `ErrorKind`.
//!
//! Host safety guarantees: installs zero OS signal handlers, executes zero `process::exit` / `abort`
//! calls, detaches the Python GIL via `py.detach` around I/O and codec/sync work, and converts any
//! unexpected Rust panic into an [`AgentSessionError`].

#![forbid(unsafe_code)]
#![deny(missing_docs)]

mod convert;

use agent_session::{
    ActiveBranchView, AdapterWriteOptions, AgentSession, BackupRetentionPolicy, BackupTargetSpec,
    BuiltinHarness, CancellationToken, ConflictPolicy, ConvertOptions, EnvSnapshot, Error,
    ErrorKind, HandoffOptions, HarnessExtensionManifest, HarnessName, HookSyncTrigger,
    IncompleteTail, LowerOptions, NativeSessionPayload, PeerSnapshot, PeerTarget, ProjectionLedger,
    ProjectionRecord, RedactOptions, RedactionPatternBundle, RedactionRule, ResourceLimits,
    SchemaValidateOptions, SerializeFormat, SessionEntry, StreamFrameReader, SyncAction, SyncEvent,
    SyncOptions, TunnelEncoding, TunnelPolicy,
};
use convert::{
    PyConvertOutcome, json_to_py, opt_py_input_to_json_str, py_input_to_json_str,
    py_to_json_default,
};
use pyo3::create_exception;
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::PyList;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::any::Any;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::Duration;

const SCHEMA_SESSION_TEXT: &str = include_str!("../../../../schema/agent-session.schema.json");
const SCHEMA_STREAM_TEXT: &str =
    include_str!("../../../../schema/agent-session-stream.schema.json");
const SCHEMA_EXTENSION_TEXT: &str =
    include_str!("../../../../schema/agent-session-extension.schema.json");

create_exception!(
    agent_session,
    AgentSessionError,
    PyException,
    "Base exception raised for all Agent Session errors (exposes .code, .kind, .path, .recoverable)."
);
create_exception!(
    agent_session,
    ValidationError,
    AgentSessionError,
    "Schema, $dynamicRef, two-pass manifest, or namespace validation error."
);
create_exception!(
    agent_session,
    CodecError,
    AgentSessionError,
    "Wire or native transcript decoding/encoding error."
);
create_exception!(
    agent_session,
    RequiredExtensionRefusal,
    AgentSessionError,
    "Unresolvable extension declared with required=True."
);
create_exception!(
    agent_session,
    StrictLosslessRefusal,
    AgentSessionError,
    "Conversion or lowering incurred semantic degradation under strict lossless mode."
);
create_exception!(
    agent_session,
    ConflictError,
    AgentSessionError,
    "Concurrent peer divergence refused under strict_linear conflict policy."
);
create_exception!(
    agent_session,
    LockContentionDeferred,
    AgentSessionError,
    "Active writer lock contention or sync deadline caused clean deferral."
);
create_exception!(
    agent_session,
    IoError,
    AgentSessionError,
    "Filesystem, WAL database, or compressed rollout I/O error."
);
create_exception!(
    agent_session,
    IntegrityMismatchError,
    AgentSessionError,
    "Digest mismatch, corrupted tunnel checksum, or unfinalized dirty rollback journal."
);
create_exception!(
    agent_session,
    ResourceLimitExceeded,
    AgentSessionError,
    "Nesting depth, array length, stream frame byte size, or decompressed byte limit exceeded."
);

const PUBLIC_NAMES: [&str; 18] = [
    "AgentSessionError",
    "CodecError",
    "ConflictError",
    "Engine",
    "IntegrityMismatchError",
    "IoError",
    "LockContentionDeferred",
    "PortableEngine",
    "RequiredExtensionRefusal",
    "ResourceLimitExceeded",
    "StreamFrameReader",
    "StrictLosslessRefusal",
    "ValidationError",
    "WatchEventIterator",
    "__version__",
    "extension_schema_text",
    "json_schema_text",
    "stream_schema_text",
];

fn error_kind_str(kind: ErrorKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| "codec_error".to_owned())
}

fn domain_err_to_pyerr(py: Python<'_>, err: &Error) -> PyErr {
    let exc_type = match err.kind {
        ErrorKind::ValidationError => py.get_type::<ValidationError>(),
        ErrorKind::CodecError => py.get_type::<CodecError>(),
        ErrorKind::RequiredExtensionRefusal => py.get_type::<RequiredExtensionRefusal>(),
        ErrorKind::StrictLosslessRefusal => py.get_type::<StrictLosslessRefusal>(),
        ErrorKind::ConflictError => py.get_type::<ConflictError>(),
        ErrorKind::LockContentionDeferred => py.get_type::<LockContentionDeferred>(),
        ErrorKind::IoError => py.get_type::<IoError>(),
        ErrorKind::IntegrityMismatchError => py.get_type::<IntegrityMismatchError>(),
        ErrorKind::ResourceLimitExceeded => py.get_type::<ResourceLimitExceeded>(),
        _ => py.get_type::<AgentSessionError>(),
    };
    let py_err = PyErr::from_type(exc_type, (err.message.clone(),));
    let instance = py_err.value(py);
    let _ = instance.setattr("code", err.code);
    let _ = instance.setattr("kind", error_kind_str(err.kind));
    let _ = instance.setattr("path", err.path.as_deref());
    let _ = instance.setattr("recoverable", err.recoverable);
    py_err
}

fn outcome_to_pyerr(py: Python<'_>, outcome: PyConvertOutcome) -> PyErr {
    match outcome {
        PyConvertOutcome::Py(err) => err,
        PyConvertOutcome::Domain(err) => domain_err_to_pyerr(py, &err),
    }
}

fn panic_payload_msg(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected internal panic inside agent-session Python extension".to_owned()
    }
}

fn detach_guarded<F, T>(py: Python<'_>, work: F) -> PyResult<T>
where
    F: FnOnce() -> Result<T, Error> + Send,
    T: Send,
{
    let outcome = py.detach(|| std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)));
    match outcome {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(err)) => Err(domain_err_to_pyerr(py, &err)),
        Err(payload) => Err(domain_err_to_pyerr(
            py,
            &Error::codec("INTERNAL_PANIC", panic_payload_msg(payload)),
        )),
    }
}

fn to_json_val<T: Serialize>(value: &T, label: &str) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|err| {
        Error::codec(
            "PY_SERIALIZE_ERROR",
            format!("failed serializing {label}: {err}"),
        )
    })
}

fn return_json<'py>(py: Python<'py>, value: Value) -> PyResult<Py<PyAny>> {
    json_to_py(py, value).map(Bound::unbind)
}

#[derive(Debug, Default, Deserialize)]
struct SchemaValidateOptionsInput {
    #[serde(default)]
    allow_unresolved_optional_extensions: Option<bool>,
    #[serde(default)]
    allow_unknown_required_extensions: Option<bool>,
}

impl From<SchemaValidateOptionsInput> for SchemaValidateOptions {
    fn from(input: SchemaValidateOptionsInput) -> Self {
        let mut opts = Self::strict();
        if let Some(v) = input.allow_unresolved_optional_extensions {
            opts = opts.with_allow_unresolved_optional_extensions(v);
        }
        if let Some(v) = input.allow_unknown_required_extensions {
            opts = opts.with_allow_unknown_required_extensions(v);
        }
        opts
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SerializeFormatInput {
    Compact,
    Pretty,
    #[serde(alias = "canonical_rfc8785")]
    Canonical,
}

impl From<SerializeFormatInput> for SerializeFormat {
    fn from(v: SerializeFormatInput) -> Self {
        match v {
            SerializeFormatInput::Compact => Self::Compact,
            SerializeFormatInput::Pretty => Self::Pretty,
            SerializeFormatInput::Canonical => Self::CanonicalRfc8785,
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum TunnelPolicyInput {
    Auto,
    Force,
    #[serde(alias = "never")]
    Disabled,
}

impl From<TunnelPolicyInput> for TunnelPolicy {
    fn from(v: TunnelPolicyInput) -> Self {
        match v {
            TunnelPolicyInput::Auto => Self::Auto,
            TunnelPolicyInput::Force => Self::Force,
            TunnelPolicyInput::Disabled => Self::Disabled,
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct RedactOptionsInput {
    #[serde(default)]
    redact_secrets: Option<bool>,
    #[serde(default)]
    redact_home_paths: Option<bool>,
    #[serde(default)]
    strip_crypto_reasoning: Option<bool>,
    #[serde(default)]
    strip_raw_origins: Option<bool>,
}

impl From<RedactOptionsInput> for RedactOptions {
    fn from(input: RedactOptionsInput) -> Self {
        let mut opts = Self::default();
        if let Some(v) = input.redact_secrets {
            opts.redact_secrets = v;
        }
        if let Some(v) = input.redact_home_paths {
            opts.redact_home_paths = v;
        }
        if let Some(v) = input.strip_crypto_reasoning {
            opts.strip_crypto_reasoning = v;
        }
        if let Some(v) = input.strip_raw_origins {
            opts.strip_raw_origins = v;
        }
        opts
    }
}

#[derive(Debug, Deserialize)]
struct ConvertOptionsInput {
    target_harness: String,
    #[serde(default)]
    tunnel_policy: Option<TunnelPolicyInput>,
    #[serde(default)]
    strict_lossless: Option<bool>,
    #[serde(default)]
    allow_unknown_required_extensions: Option<bool>,
    #[serde(default)]
    redact_options: Option<RedactOptionsInput>,
    #[serde(default)]
    dry_run: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct LowerOptionsInput {
    #[serde(default)]
    target_harness: Option<String>,
    #[serde(default)]
    tunnel_policy: Option<TunnelPolicyInput>,
    #[serde(default)]
    tunnel_encoding: Option<TunnelEncoding>,
    #[serde(default)]
    strict_lossless: Option<bool>,
    #[serde(default)]
    allow_unknown_required_extensions: Option<bool>,
    #[serde(default)]
    dry_run: Option<bool>,
    #[serde(default)]
    created_at: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct AdapterWriteOptionsInput {
    #[serde(default)]
    lower_options: Option<LowerOptionsInput>,
    #[serde(default)]
    dry_run: Option<bool>,
    #[serde(default)]
    create_backup: Option<bool>,
    #[serde(default)]
    lock_wait_ms: Option<u64>,
    #[serde(default)]
    prune_backups: Option<bool>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ConflictPolicyInput {
    ForkBranch,
    #[serde(alias = "ForkBranch")]
    ForkBranchPascal,
    StrictLinear,
    #[serde(alias = "StrictLinear")]
    StrictLinearPascal,
}

impl From<ConflictPolicyInput> for ConflictPolicy {
    fn from(v: ConflictPolicyInput) -> Self {
        match v {
            ConflictPolicyInput::ForkBranch | ConflictPolicyInput::ForkBranchPascal => {
                Self::ForkBranch
            }
            ConflictPolicyInput::StrictLinear | ConflictPolicyInput::StrictLinearPascal => {
                Self::StrictLinear
            }
        }
    }
}

#[derive(Debug, Default, Deserialize)]
struct SyncOptionsInput {
    #[serde(default)]
    dry_run: Option<bool>,
    #[serde(default)]
    conflict_policy: Option<ConflictPolicyInput>,
    #[serde(default)]
    tunnel_policy: Option<TunnelPolicyInput>,
    #[serde(default)]
    strict_lossless: Option<bool>,
    #[serde(default)]
    lock_wait_ms: Option<u64>,
    #[serde(default)]
    deadline_ms: Option<u64>,
    #[serde(default)]
    create_backup: Option<bool>,
    #[serde(default)]
    prune_backups: Option<bool>,
    #[serde(default)]
    defer_on_lock_contention: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct HookSyncTriggerInput {
    hook_event: String,
    source_harness: String,
    #[serde(default)]
    source_path: Option<PathBuf>,
    #[serde(default)]
    deadline_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct HandoffOptionsInput {
    #[serde(default)]
    target_harness: Option<String>,
    #[serde(default)]
    stream_id: Option<String>,
    #[serde(default)]
    max_entries: Option<usize>,
    #[serde(default)]
    include_reasoning: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct TraverseOptionsInput {
    #[serde(default)]
    stream_id: Option<String>,
    #[serde(default = "default_true")]
    apply_context_edits: bool,
    #[serde(default)]
    follow_logical_parents: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct PeerSnapshotInput {
    harness: HarnessName,
    #[serde(default)]
    observed_cursor: agent_session::SyncCursor,
    #[serde(default)]
    observed_row_count: Option<u64>,
    #[serde(default)]
    observed_first_row_id: Option<agent_session::NativeRowId>,
    #[serde(default)]
    observed_first_row_hash: Option<String>,
    #[serde(default)]
    inbound_entries: Vec<SessionEntry>,
    #[serde(default)]
    base_canonical_entry_id: Option<String>,
    observed_at: String,
}

impl From<PeerSnapshotInput> for PeerSnapshot {
    fn from(dto: PeerSnapshotInput) -> Self {
        Self {
            harness: dto.harness,
            observed_cursor: dto.observed_cursor,
            observed_row_count: dto.observed_row_count,
            observed_first_row_id: dto.observed_first_row_id,
            observed_first_row_hash: dto.observed_first_row_hash,
            inbound_entries: dto.inbound_entries,
            base_canonical_entry_id: dto.base_canonical_entry_id,
            observed_at: dto.observed_at,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum ProjectionLedgerInput {
    Object { records: Vec<ProjectionRecord> },
    Array(Vec<ProjectionRecord>),
}

#[derive(Debug, Deserialize)]
struct PeerTargetInput {
    harness: String,
    path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct BackupTargetSpecInput {
    harness: String,
    #[serde(alias = "path")]
    original_path: PathBuf,
}

#[derive(Debug, Default, Deserialize)]
struct BackupRetentionPolicyInput {
    #[serde(default)]
    max_backups_per_session: Option<usize>,
    #[serde(default)]
    max_backup_age_secs: Option<u64>,
    #[serde(default)]
    max_backup_bytes: Option<u64>,
}

impl From<BackupRetentionPolicyInput> for BackupRetentionPolicy {
    fn from(input: BackupRetentionPolicyInput) -> Self {
        let mut p = Self::default();
        if input.max_backups_per_session.is_some() {
            p.max_backups_per_session = input.max_backups_per_session;
        }
        if input.max_backup_age_secs.is_some() {
            p.max_backup_age_secs = input.max_backup_age_secs;
        }
        if input.max_backup_bytes.is_some() {
            p.max_backup_bytes = input.max_backup_bytes;
        }
        p
    }
}

fn build_lower_options(harness: HarnessName, input: LowerOptionsInput) -> LowerOptions {
    let mut opts = LowerOptions::new(harness);
    if let Some(v) = input.strict_lossless {
        opts.strict_lossless = v;
    }
    if let Some(v) = input.tunnel_policy {
        opts.tunnel_policy = v.into();
    }
    if let Some(v) = input.tunnel_encoding {
        opts.tunnel_encoding = v;
    }
    if let Some(v) = input.allow_unknown_required_extensions {
        opts.allow_unknown_required_extensions = v;
    }
    if let Some(v) = input.dry_run {
        opts.dry_run = v;
    }
    if let Some(ts) = input.created_at {
        opts.created_at = Some(ts);
    }
    opts
}

fn build_convert_options(input: ConvertOptionsInput) -> Result<ConvertOptions, Error> {
    let target = HarnessName::parse(input.target_harness)?;
    let mut opts = ConvertOptions::new(target);
    if let Some(v) = input.tunnel_policy {
        opts.tunnel_policy = v.into();
    }
    if let Some(v) = input.strict_lossless {
        opts.strict_lossless = v;
    }
    if let Some(v) = input.allow_unknown_required_extensions {
        opts.allow_unknown_required_extensions = v;
    }
    if let Some(r) = input.redact_options {
        opts.redact_options = Some(r.into());
    }
    if let Some(v) = input.dry_run {
        opts.dry_run = v;
    }
    Ok(opts)
}

fn build_sync_options(raw: Option<String>) -> Result<SyncOptions, Error> {
    let mut opts = SyncOptions::default();
    if let Some(raw_str) = raw {
        let dto: SyncOptionsInput = serde_json::from_str(&raw_str).map_err(|err| {
            Error::validation(
                "INVALID_SYNC_OPTIONS",
                format!("invalid SyncOptions: {err}"),
            )
        })?;
        if let Some(v) = dto.dry_run {
            opts.dry_run = v;
        }
        if let Some(v) = dto.conflict_policy {
            opts.conflict_policy = v.into();
        }
        if let Some(v) = dto.tunnel_policy {
            opts.tunnel_policy = v.into();
        }
        if let Some(v) = dto.strict_lossless {
            opts.strict_lossless = v;
        }
        if let Some(ms) = dto.lock_wait_ms {
            opts.lock_wait = Duration::from_millis(ms);
        }
        if let Some(ms) = dto.deadline_ms {
            opts.deadline = Some(Duration::from_millis(ms));
        }
        if let Some(v) = dto.create_backup {
            opts.create_backup = v;
        }
        if let Some(v) = dto.prune_backups {
            opts.prune_backups = v;
        }
        if let Some(v) = dto.defer_on_lock_contention {
            opts.defer_on_lock_contention = v;
        }
    }
    Ok(opts)
}

fn sync_plan_to_value(plan: &agent_session::SyncPlan) -> Value {
    let actions: Vec<Value> = plan
        .actions
        .iter()
        .map(|action| match action {
            SyncAction::AppendCompactionEpoch {
                harness,
                previous_epoch,
                new_epoch,
                entry,
            } => json!({
                "action": "append_compaction_epoch",
                "harness": harness,
                "previous_epoch": previous_epoch,
                "new_epoch": new_epoch,
                "entry": entry,
            }),
            SyncAction::IngestCanonicalEntry { entry } => json!({
                "action": "ingest_canonical_entry",
                "entry": entry,
            }),
            SyncAction::ForkDivergentBranch {
                harness,
                new_stream,
                attached_entries,
            } => json!({
                "action": "fork_divergent_branch",
                "harness": harness,
                "new_stream": new_stream,
                "attached_entries": attached_entries,
            }),
            SyncAction::ProjectEntryToTarget {
                target_harness,
                canonical_entry,
                canonical_content_hash,
            } => json!({
                "action": "project_entry_to_target",
                "target_harness": target_harness,
                "canonical_entry": canonical_entry,
                "canonical_content_hash": canonical_content_hash,
            }),
            SyncAction::AdvanceCursor { harness, cursor } => json!({
                "action": "advance_cursor",
                "harness": harness,
                "cursor": cursor,
            }),
            _ => json!({ "action": "unknown" }),
        })
        .collect();
    json!({
        "actions": actions,
        "echoed_suppressed": plan.echoed_suppressed,
        "is_noop": plan.is_noop,
    })
}

fn active_branch_to_value(view: &ActiveBranchView) -> Value {
    json!({
        "stream": view.stream,
        "entries": view.entries,
        "omitted_entry_ids": view.omitted_entry_ids,
        "replaced_entry_ids": view.replaced_entry_ids,
    })
}

fn incomplete_tail_to_value(tail: IncompleteTail) -> Value {
    json!({
        "offset": tail.offset,
        "buffered_bytes": tail.buffered_bytes,
    })
}

fn parse_limits_opt(py: Python<'_>, limits: Option<&Bound<'_, PyAny>>) -> PyResult<ResourceLimits> {
    match opt_py_input_to_json_str(
        limits,
        "limits",
        agent_session::DEFAULT_MAX_NESTING_DEPTH,
        agent_session::DEFAULT_MAX_ARRAY_LENGTH,
    ) {
        Ok(Some(raw)) => serde_json::from_str::<ResourceLimits>(&raw).map_err(|err| {
            domain_err_to_pyerr(
                py,
                &Error::validation("INVALID_RESOURCE_LIMITS", format!("invalid limits: {err}")),
            )
        }),
        Ok(None) => Ok(ResourceLimits::default()),
        Err(outcome) => Err(outcome_to_pyerr(py, outcome)),
    }
}

/// Bounded streaming JSONL reader decoding incremental chunks into validated `StreamFrame` dicts
/// while reporting soft `incomplete_tail` watermarks.
#[pyclass(name = "StreamFrameReader", module = "agent_session")]
pub struct PyStreamFrameReader {
    inner: StreamFrameReader,
}

#[pymethods]
impl PyStreamFrameReader {
    #[new]
    #[pyo3(signature = (limits=None))]
    fn new(py: Python<'_>, limits: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let parsed = parse_limits_opt(py, limits)?;
        Ok(Self {
            inner: StreamFrameReader::new(parsed),
        })
    }

    fn push_chunk(&mut self, py: Python<'_>, chunk: &str) -> PyResult<Py<PyAny>> {
        let batch = self
            .inner
            .push_chunk(chunk.as_bytes())
            .map_err(|err| domain_err_to_pyerr(py, &err))?;
        let val = to_json_val(
            &json!({
                "frames": batch.frames,
                "incomplete_tail": batch.incomplete_tail.map(incomplete_tail_to_value),
            }),
            "DecodedStreamBatch",
        )
        .map_err(|err| domain_err_to_pyerr(py, &err))?;
        return_json(py, val)
    }

    fn incomplete_tail(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self.inner.incomplete_tail() {
            Some(tail) => return_json(py, incomplete_tail_to_value(tail)),
            None => Ok(py.None()),
        }
    }
}

/// Iterator over collected [`SyncEvent`] dicts returned by [`Engine::watch_sessions`].
#[pyclass(module = "agent_session")]
pub struct WatchEventIterator {
    cycles: usize,
    iter: std::vec::IntoIter<Value>,
}

#[pymethods]
impl WatchEventIterator {
    /// Total cooperative polling cycles completed before returning.
    #[getter]
    const fn cycles(&self) -> usize {
        self.cycles
    }

    fn __iter__(slf: PyRef<'_, Self>) -> PyRef<'_, Self> {
        slf
    }

    fn __next__(&mut self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        match self.iter.next() {
            Some(val) => Ok(Some(return_json(py, val)?)),
            None => Ok(None),
        }
    }
}

/// Profile A sans-I/O Agent Session engine safe for pure in-memory parsing, Draft 2020-12
/// validation, codecs, conversion, planning, queries, handoffs, and redaction.
#[pyclass(frozen, module = "agent_session")]
pub struct PortableEngine {
    inner: RwLock<PortableEngineCore>,
}

struct PortableEngineCore {
    limits: ResourceLimits,
    engine: agent_session::PortableEngine,
}

#[pymethods]
impl PortableEngine {
    #[new]
    #[pyo3(signature = (limits=None))]
    fn new(py: Python<'_>, limits: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        let parsed = parse_limits_opt(py, limits)?;
        let engine = agent_session::PortableEngine::builder()
            .with_limits(parsed.clone())
            .build();
        Ok(Self {
            inner: RwLock::new(PortableEngineCore {
                limits: parsed,
                engine,
            }),
        })
    }

    fn parse_session(&self, py: Python<'_>, document: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            document,
            "document",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let val = detach_guarded(py, || {
            let guard = self.read_core()?;
            let session = guard.engine.parse_session(&raw)?;
            to_json_val(&session, "AgentSession")
        })?;
        return_json(py, val)
    }

    fn parse_stream_frame(&self, py: Python<'_>, line: &str) -> PyResult<Py<PyAny>> {
        let val = detach_guarded(py, || {
            let guard = self.read_core()?;
            let frame = guard.engine.parse_stream_frame(line)?;
            to_json_val(&frame, "StreamFrame")
        })?;
        return_json(py, val)
    }

    #[pyo3(signature = (session, format="pretty"))]
    fn serialize_session(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        format: &str,
    ) -> PyResult<String> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        detach_guarded(py, || {
            let quoted = serde_json::to_string(format).unwrap_or_else(|_| "\"pretty\"".to_owned());
            let fmt: SerializeFormatInput = serde_json::from_str(&quoted).map_err(|err| {
                Error::validation(
                    "INVALID_SERIALIZE_FORMAT",
                    format!("unsupported format '{format}': {err}"),
                )
            })?;
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            guard.engine.serialize_session(&parsed, fmt.into())
        })
    }

    #[pyo3(signature = (document, options=None))]
    fn validate_session(
        &self,
        py: Python<'_>,
        document: &Bound<'_, PyAny>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let doc_raw = py_input_to_json_str(
            document,
            "document",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let report = detach_guarded(py, || {
            let opts: SchemaValidateOptions = match opts_raw {
                Some(raw_opts) => {
                    let dto: SchemaValidateOptionsInput =
                        serde_json::from_str(&raw_opts).map_err(|err| {
                            Error::validation(
                                "INVALID_VALIDATE_OPTIONS",
                                format!("invalid validation options: {err}"),
                            )
                        })?;
                    dto.into()
                }
                None => SchemaValidateOptions::strict(),
            };
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&doc_raw)?;
            guard.engine.validate_session(&parsed, &opts)?;
            Ok(json!({
                "valid": true,
                "spec_version": parsed.spec_version,
                "session_id": parsed.session.id,
                "source_harness": parsed.session.origin.harness,
                "stream_count": parsed.streams.len(),
                "entry_count": parsed.entries.len(),
                "optional_unknown_extensions": Vec::<String>::new(),
            }))
        })?;
        return_json(py, report)
    }

    fn validate_manifest(
        &self,
        py: Python<'_>,
        manifest: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let val = py_to_json_default(manifest, "manifest").map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_core()?;
            let m = guard.engine.validate_manifest(&val)?;
            to_json_val(&m, "HarnessExtensionManifest")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (manifest, alias_uri=None))]
    fn register_manifest(
        &self,
        py: Python<'_>,
        manifest: &Bound<'_, PyAny>,
        alias_uri: Option<String>,
    ) -> PyResult<Py<PyAny>> {
        let val = py_to_json_default(manifest, "manifest").map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let parsed: HarnessExtensionManifest = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_EXTENSION_MANIFEST",
                    format!("invalid HarnessExtensionManifest: {err}"),
                )
            })?;
            let mut guard = self.write_core()?;
            guard
                .engine
                .register_manifest(alias_uri.as_deref(), parsed.clone())?;
            to_json_val(&parsed, "HarnessExtensionManifest")
        })?;
        return_json(py, out)
    }

    fn register_declarative_mapper(
        &self,
        py: Python<'_>,
        spec_uri: String,
        crosswalk_spec: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let spec_val = py_to_json_default(crosswalk_spec, "crosswalk_spec")
            .map_err(|o| outcome_to_pyerr(py, o))?;
        detach_guarded(py, || {
            let mut guard = self.write_core()?;
            guard.engine.register_declarative_mapper(spec_uri, spec_val)
        })
    }

    fn register_redaction_bundle(&self, py: Python<'_>, bundle: &Bound<'_, PyAny>) -> PyResult<()> {
        let val = py_to_json_default(bundle, "bundle").map_err(|o| outcome_to_pyerr(py, o))?;
        detach_guarded(py, || {
            let bundle_typed: RedactionPatternBundle = if val.is_array() {
                let rules: Vec<RedactionRule> = serde_json::from_value(val).map_err(|err| {
                    Error::validation(
                        "INVALID_REDACTION_BUNDLE",
                        format!("invalid RedactionRule array: {err}"),
                    )
                })?;
                RedactionPatternBundle {
                    version: None,
                    rules,
                }
            } else {
                serde_json::from_value(val).map_err(|err| {
                    Error::validation(
                        "INVALID_REDACTION_BUNDLE",
                        format!("invalid RedactionPatternBundle: {err}"),
                    )
                })?
            };
            let mut guard = self.write_core()?;
            guard.engine.register_redaction_bundle(&bundle_typed)
        })
    }

    fn decode_native(&self, py: Python<'_>, payload: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let val = py_to_json_default(payload, "payload").map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let native: NativeSessionPayload = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_NATIVE_PAYLOAD",
                    format!("invalid NativeSessionPayload: {err}"),
                )
            })?;
            let guard = self.read_core()?;
            let decoded = guard.engine.decode_native(&native)?;
            Ok(json!({
                "session": decoded.session,
                "incomplete_tail": decoded.incomplete_tail.map(incomplete_tail_to_value),
            }))
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, target_harness, options=None))]
    fn encode_native(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        target_harness: &str,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let target_str = target_harness.to_owned();
        let out = detach_guarded(py, || {
            let target = BuiltinHarness::from_str_opt(&target_str).ok_or_else(|| {
                Error::validation(
                    "INVALID_TARGET_HARNESS",
                    format!("unsupported built-in harness '{target_str}'"),
                )
            })?;
            let h_name = HarnessName::Builtin(target);
            let lower_opts = match opts_raw {
                Some(raw_o) => {
                    let dto: LowerOptionsInput = serde_json::from_str(&raw_o).map_err(|err| {
                        Error::validation(
                            "INVALID_LOWER_OPTIONS",
                            format!("invalid LowerOptions: {err}"),
                        )
                    })?;
                    build_lower_options(h_name, dto)
                }
                None => LowerOptions::new(h_name),
            };
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let encoded = guard.engine.encode_native(&parsed, target, &lower_opts)?;
            Ok(json!({
                "native": encoded.native,
                "fidelity_report": encoded.fidelity_report,
            }))
        })?;
        return_json(py, out)
    }

    fn convert_session(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        options: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let dto: ConvertOptionsInput = serde_json::from_str(&opts_raw).map_err(|err| {
                Error::validation(
                    "INVALID_CONVERT_OPTIONS",
                    format!("invalid ConvertOptions: {err}"),
                )
            })?;
            let opts = build_convert_options(dto)?;
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let res = guard.engine.convert_session(&parsed, &opts)?;
            Ok(json!({
                "native": res.payload,
                "canonical_session": res.canonical_session,
                "fidelity_report": res.fidelity_report,
                "redaction_summary": res.redaction_summary,
                "dry_run": res.dry_run,
            }))
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (canonical, peers, ledger=None, conflict_policy="fork_branch"))]
    fn plan_delta_sync(
        &self,
        py: Python<'_>,
        canonical: &Bound<'_, PyAny>,
        peers: &Bound<'_, PyAny>,
        ledger: Option<&Bound<'_, PyAny>>,
        conflict_policy: &str,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            canonical,
            "canonical",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let peers_raw = py_input_to_json_str(
            peers,
            "peers",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let ledger_raw = opt_py_input_to_json_str(
            ledger,
            "ledger",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let policy_str = conflict_policy.to_owned();
        let out = detach_guarded(py, || {
            let peer_dtos: Vec<PeerSnapshotInput> =
                serde_json::from_str(&peers_raw).map_err(|err| {
                    Error::validation("INVALID_PEERS", format!("invalid peers JSON: {err}"))
                })?;
            let snaps: Vec<PeerSnapshot> = peer_dtos.into_iter().map(Into::into).collect();
            let mut ledger_typed = ProjectionLedger::new();
            if let Some(raw_l) = ledger_raw {
                let parsed: ProjectionLedgerInput =
                    serde_json::from_str(&raw_l).map_err(|err| {
                        Error::validation(
                            "INVALID_PROJECTION_LEDGER",
                            format!("invalid ProjectionLedger: {err}"),
                        )
                    })?;
                let records = match parsed {
                    ProjectionLedgerInput::Object { records } => records,
                    ProjectionLedgerInput::Array(records) => records,
                };
                for rec in records {
                    ledger_typed.record_projection(rec);
                }
            }
            let policy = match policy_str.as_str() {
                "fork_branch" | "ForkBranch" => ConflictPolicy::ForkBranch,
                "strict_linear" | "StrictLinear" => ConflictPolicy::StrictLinear,
                other => {
                    return Err(Error::validation(
                        "INVALID_CONFLICT_POLICY",
                        format!("unknown conflict_policy '{other}'"),
                    ));
                }
            };
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let plan = guard
                .engine
                .plan_delta_sync(&parsed, &snaps, &ledger_typed, policy)?;
            Ok(sync_plan_to_value(&plan))
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, options=None))]
    fn traverse_active_branch(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let opts: TraverseOptionsInput = match opts_raw {
                Some(raw_o) => serde_json::from_str(&raw_o).map_err(|err| {
                    Error::validation(
                        "INVALID_TRAVERSE_OPTIONS",
                        format!("invalid traverse options: {err}"),
                    )
                })?,
                None => TraverseOptionsInput::default(),
            };
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let view = guard.engine.traverse_active_branch(
                &parsed,
                opts.stream_id.as_deref(),
                opts.apply_context_edits,
                opts.follow_logical_parents,
            )?;
            Ok(active_branch_to_value(&view))
        })?;
        return_json(py, out)
    }

    fn list_streams(&self, py: Python<'_>, session: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            to_json_val(&guard.engine.list_streams(&parsed), "ExecutionStream[]")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, stream_id=None))]
    fn query_transcript(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        stream_id: Option<String>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let res = guard
                .engine
                .query_transcript(&parsed, stream_id.as_deref())?;
            to_json_val(&res, "TranscriptQueryResult")
        })?;
        return_json(py, out)
    }

    fn extract_permission_events(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            to_json_val(
                &guard.engine.extract_permission_events(&parsed),
                "PermissionEventEntry[]",
            )
        })?;
        return_json(py, out)
    }

    fn filter_entries(
        &self,
        py: Python<'_>,
        entries: &Bound<'_, PyAny>,
        trilean_predicate: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let entries_raw = py_input_to_json_str(
            entries,
            "entries",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let pred_val = py_to_json_default(trilean_predicate, "trilean_predicate")
            .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let typed_entries: Vec<SessionEntry> =
                serde_json::from_str(&entries_raw).map_err(|err| {
                    Error::validation("INVALID_ENTRIES", format!("invalid entries: {err}"))
                })?;
            let guard = self.read_core()?;
            let matched = guard.engine.filter_entries(&typed_entries, &pred_val)?;
            to_json_val(&matched, "SessionEntry[]")
        })?;
        return_json(py, out)
    }

    fn diff_sessions(
        &self,
        py: Python<'_>,
        left: &Bound<'_, PyAny>,
        right: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let left_raw = py_input_to_json_str(
            left,
            "left",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let right_raw = py_input_to_json_str(
            right,
            "right",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_core()?;
            let l = guard.engine.parse_session(&left_raw)?;
            let r = guard.engine.parse_session(&right_raw)?;
            let diff = guard.engine.diff_sessions(&l, &r);
            to_json_val(&diff, "SessionDiff")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, options=None))]
    fn build_handoff(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let opts = match opts_raw {
                Some(raw_o) => {
                    let dto: HandoffOptionsInput = serde_json::from_str(&raw_o).map_err(|err| {
                        Error::validation(
                            "INVALID_HANDOFF_OPTIONS",
                            format!("invalid HandoffOptions: {err}"),
                        )
                    })?;
                    let mut h = HandoffOptions::default();
                    if let Some(target) = dto.target_harness {
                        h.target_harness = Some(HarnessName::parse(target)?);
                    }
                    if dto.stream_id.is_some() {
                        h.stream_id = dto.stream_id;
                    }
                    if let Some(m) = dto.max_entries {
                        h.max_entries = m;
                    }
                    if let Some(i) = dto.include_reasoning {
                        h.include_reasoning = i;
                    }
                    h
                }
                None => HandoffOptions::default(),
            };
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let bundle = guard.engine.build_handoff(&parsed, &opts)?;
            to_json_val(&bundle, "HandoffBundle")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, options=None))]
    fn redact_session(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let opts: RedactOptions = match opts_raw {
                Some(raw_o) => {
                    let dto: RedactOptionsInput = serde_json::from_str(&raw_o).map_err(|err| {
                        Error::validation(
                            "INVALID_REDACT_OPTIONS",
                            format!("invalid RedactOptions: {err}"),
                        )
                    })?;
                    dto.into()
                }
                None => RedactOptions::default(),
            };
            let guard = self.read_core()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let (sanitized, summary) = guard.engine.redact_session(&parsed, &opts)?;
            Ok(json!({
                "session": sanitized,
                "summary": summary,
            }))
        })?;
        return_json(py, out)
    }

    fn stream_reader(&self, py: Python<'_>) -> PyResult<PyStreamFrameReader> {
        let limits = self.current_limits(py)?;
        Ok(PyStreamFrameReader {
            inner: StreamFrameReader::new(limits),
        })
    }
}

impl PortableEngine {
    fn read_core(&self) -> Result<std::sync::RwLockReadGuard<'_, PortableEngineCore>, Error> {
        self.inner
            .read()
            .map_err(|_| Error::integrity("ENGINE_LOCK_POISONED", "engine read lock was poisoned"))
    }

    fn write_core(&self) -> Result<std::sync::RwLockWriteGuard<'_, PortableEngineCore>, Error> {
        self.inner
            .write()
            .map_err(|_| Error::integrity("ENGINE_LOCK_POISONED", "engine write lock was poisoned"))
    }

    fn current_limits(&self, py: Python<'_>) -> PyResult<ResourceLimits> {
        let guard = self
            .read_core()
            .map_err(|err| domain_err_to_pyerr(py, &err))?;
        Ok(guard.limits.clone())
    }
}

/// Profile B native OS Agent Session engine supporting filesystem/SQLite/zstd adapters,
/// `agent-shim` multi-identity discovery, single-mode delta sync, crash recovery journals, and backups.
#[pyclass(frozen, module = "agent_session")]
pub struct Engine {
    inner: RwLock<NativeEngineCore>,
}

struct NativeEngineCore {
    limits: ResourceLimits,
    engine: agent_session::Engine,
}

#[pymethods]
impl Engine {
    #[new]
    #[pyo3(signature = (state_root=None, search_roots=None, env=None, retention_policy=None, limits=None))]
    fn new(
        py: Python<'_>,
        state_root: Option<String>,
        search_roots: Option<&Bound<'_, PyAny>>,
        env: Option<&Bound<'_, PyAny>>,
        retention_policy: Option<&Bound<'_, PyAny>>,
        limits: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let parsed_limits = parse_limits_opt(py, limits)?;
        let search_raw = opt_py_input_to_json_str(
            search_roots,
            "search_roots",
            parsed_limits.max_nesting_depth,
            parsed_limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let env_raw = opt_py_input_to_json_str(
            env,
            "env",
            parsed_limits.max_nesting_depth,
            parsed_limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let retention_raw = opt_py_input_to_json_str(
            retention_policy,
            "retention_policy",
            parsed_limits.max_nesting_depth,
            parsed_limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;

        let built = detach_guarded(py, || {
            let mut builder = agent_session::Engine::builder().with_limits(parsed_limits.clone());
            if let Some(root) = state_root {
                builder = builder.state_root(root);
            }
            if let Some(sr_str) = search_raw {
                let raw_map: BTreeMap<String, Vec<PathBuf>> = serde_json::from_str(&sr_str)
                    .map_err(|err| {
                        Error::validation(
                            "INVALID_SEARCH_ROOTS",
                            format!("invalid search_roots: {err}"),
                        )
                    })?;
                let mut typed = BTreeMap::new();
                for (k, v) in raw_map {
                    typed.insert(HarnessName::parse(k)?, v);
                }
                builder = builder.with_search_roots(typed);
            }
            if let Some(env_str) = env_raw {
                let env_map: BTreeMap<String, String> =
                    serde_json::from_str(&env_str).map_err(|err| {
                        Error::validation("INVALID_ENV", format!("invalid env dict: {err}"))
                    })?;
                let mut snap = EnvSnapshot::empty();
                for (k, v) in env_map {
                    snap = snap.with_var(k, v);
                }
                builder = builder.with_env_snapshot(snap);
            }
            if let Some(ret_str) = retention_raw {
                let dto: BackupRetentionPolicyInput =
                    serde_json::from_str(&ret_str).map_err(|err| {
                        Error::validation(
                            "INVALID_RETENTION_POLICY",
                            format!("invalid retention_policy: {err}"),
                        )
                    })?;
                builder = builder.with_retention_policy(dto.into());
            }
            Ok(builder.build())
        })?;

        Ok(Self {
            inner: RwLock::new(NativeEngineCore {
                limits: parsed_limits,
                engine: built,
            }),
        })
    }

    #[getter]
    fn state_root(&self, py: Python<'_>) -> PyResult<String> {
        let guard = self.read_core(py)?;
        Ok(guard.engine.state_root().display().to_string())
    }

    // ── Profile A Delegations ──────────────────────────────────────────────

    fn parse_session(&self, py: Python<'_>, document: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            document,
            "document",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let val = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let session = guard.engine.parse_session(&raw)?;
            to_json_val(&session, "AgentSession")
        })?;
        return_json(py, val)
    }

    fn parse_stream_frame(&self, py: Python<'_>, line: &str) -> PyResult<Py<PyAny>> {
        let val = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let frame = guard.engine.parse_stream_frame(line)?;
            to_json_val(&frame, "StreamFrame")
        })?;
        return_json(py, val)
    }

    #[pyo3(signature = (session, format="pretty"))]
    fn serialize_session(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        format: &str,
    ) -> PyResult<String> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        detach_guarded(py, || {
            let quoted = serde_json::to_string(format).unwrap_or_else(|_| "\"pretty\"".to_owned());
            let fmt: SerializeFormatInput = serde_json::from_str(&quoted).map_err(|err| {
                Error::validation(
                    "INVALID_SERIALIZE_FORMAT",
                    format!("unsupported format '{format}': {err}"),
                )
            })?;
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            guard.engine.serialize_session(&parsed, fmt.into())
        })
    }

    #[pyo3(signature = (document, options=None))]
    fn validate_session(
        &self,
        py: Python<'_>,
        document: &Bound<'_, PyAny>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let doc_raw = py_input_to_json_str(
            document,
            "document",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let report = detach_guarded(py, || {
            let opts: SchemaValidateOptions = match opts_raw {
                Some(raw_opts) => {
                    let dto: SchemaValidateOptionsInput =
                        serde_json::from_str(&raw_opts).map_err(|err| {
                            Error::validation(
                                "INVALID_VALIDATE_OPTIONS",
                                format!("invalid validation options: {err}"),
                            )
                        })?;
                    dto.into()
                }
                None => SchemaValidateOptions::strict(),
            };
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&doc_raw)?;
            guard.engine.validate_session(&parsed, &opts)?;
            Ok(json!({
                "valid": true,
                "spec_version": parsed.spec_version,
                "session_id": parsed.session.id,
                "source_harness": parsed.session.origin.harness,
                "stream_count": parsed.streams.len(),
                "entry_count": parsed.entries.len(),
                "optional_unknown_extensions": Vec::<String>::new(),
            }))
        })?;
        return_json(py, report)
    }

    fn validate_manifest(
        &self,
        py: Python<'_>,
        manifest: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let val = py_to_json_default(manifest, "manifest").map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let m = guard.engine.validate_manifest(&val)?;
            to_json_val(&m, "HarnessExtensionManifest")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (manifest, alias_uri=None))]
    fn register_manifest(
        &self,
        py: Python<'_>,
        manifest: &Bound<'_, PyAny>,
        alias_uri: Option<String>,
    ) -> PyResult<Py<PyAny>> {
        let val = py_to_json_default(manifest, "manifest").map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let parsed: HarnessExtensionManifest = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_EXTENSION_MANIFEST",
                    format!("invalid HarnessExtensionManifest: {err}"),
                )
            })?;
            let mut guard = self.write_inner()?;
            guard
                .engine
                .register_manifest(alias_uri.as_deref(), parsed.clone())?;
            to_json_val(&parsed, "HarnessExtensionManifest")
        })?;
        return_json(py, out)
    }

    fn register_declarative_mapper(
        &self,
        py: Python<'_>,
        spec_uri: String,
        crosswalk_spec: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let spec_val = py_to_json_default(crosswalk_spec, "crosswalk_spec")
            .map_err(|o| outcome_to_pyerr(py, o))?;
        detach_guarded(py, || {
            let mut guard = self.write_inner()?;
            guard.engine.register_declarative_mapper(spec_uri, spec_val)
        })
    }

    fn register_redaction_bundle(&self, py: Python<'_>, bundle: &Bound<'_, PyAny>) -> PyResult<()> {
        let val = py_to_json_default(bundle, "bundle").map_err(|o| outcome_to_pyerr(py, o))?;
        detach_guarded(py, || {
            let bundle_typed: RedactionPatternBundle = if val.is_array() {
                let rules: Vec<RedactionRule> = serde_json::from_value(val).map_err(|err| {
                    Error::validation(
                        "INVALID_REDACTION_BUNDLE",
                        format!("invalid RedactionRule array: {err}"),
                    )
                })?;
                RedactionPatternBundle {
                    version: None,
                    rules,
                }
            } else {
                serde_json::from_value(val).map_err(|err| {
                    Error::validation(
                        "INVALID_REDACTION_BUNDLE",
                        format!("invalid RedactionPatternBundle: {err}"),
                    )
                })?
            };
            let mut guard = self.write_inner()?;
            guard.engine.register_redaction_bundle(&bundle_typed)
        })
    }

    fn decode_native(&self, py: Python<'_>, payload: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let val = py_to_json_default(payload, "payload").map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let native: NativeSessionPayload = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_NATIVE_PAYLOAD",
                    format!("invalid NativeSessionPayload: {err}"),
                )
            })?;
            let guard = self.read_inner()?;
            let decoded = guard.engine.decode_native(&native)?;
            Ok(json!({
                "session": decoded.session,
                "incomplete_tail": decoded.incomplete_tail.map(incomplete_tail_to_value),
            }))
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, target_harness, options=None))]
    fn encode_native(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        target_harness: &str,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let target_str = target_harness.to_owned();
        let out = detach_guarded(py, || {
            let target = BuiltinHarness::from_str_opt(&target_str).ok_or_else(|| {
                Error::validation(
                    "INVALID_TARGET_HARNESS",
                    format!("unsupported built-in harness '{target_str}'"),
                )
            })?;
            let h_name = HarnessName::Builtin(target);
            let lower_opts = match opts_raw {
                Some(raw_o) => {
                    let dto: LowerOptionsInput = serde_json::from_str(&raw_o).map_err(|err| {
                        Error::validation(
                            "INVALID_LOWER_OPTIONS",
                            format!("invalid LowerOptions: {err}"),
                        )
                    })?;
                    build_lower_options(h_name, dto)
                }
                None => LowerOptions::new(h_name),
            };
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let encoded = guard.engine.encode_native(&parsed, target, &lower_opts)?;
            Ok(json!({
                "native": encoded.native,
                "fidelity_report": encoded.fidelity_report,
            }))
        })?;
        return_json(py, out)
    }

    fn convert_session(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        options: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let dto: ConvertOptionsInput = serde_json::from_str(&opts_raw).map_err(|err| {
                Error::validation(
                    "INVALID_CONVERT_OPTIONS",
                    format!("invalid ConvertOptions: {err}"),
                )
            })?;
            let opts = build_convert_options(dto)?;
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let res = guard.engine.convert_session(&parsed, &opts)?;
            Ok(json!({
                "native": res.payload,
                "canonical_session": res.canonical_session,
                "fidelity_report": res.fidelity_report,
                "redaction_summary": res.redaction_summary,
                "dry_run": res.dry_run,
            }))
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (canonical, peers, ledger=None, conflict_policy="fork_branch"))]
    fn plan_delta_sync(
        &self,
        py: Python<'_>,
        canonical: &Bound<'_, PyAny>,
        peers: &Bound<'_, PyAny>,
        ledger: Option<&Bound<'_, PyAny>>,
        conflict_policy: &str,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            canonical,
            "canonical",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let peers_raw = py_input_to_json_str(
            peers,
            "peers",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let ledger_raw = opt_py_input_to_json_str(
            ledger,
            "ledger",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let policy_str = conflict_policy.to_owned();
        let out = detach_guarded(py, || {
            let peer_dtos: Vec<PeerSnapshotInput> =
                serde_json::from_str(&peers_raw).map_err(|err| {
                    Error::validation("INVALID_PEERS", format!("invalid peers JSON: {err}"))
                })?;
            let snaps: Vec<PeerSnapshot> = peer_dtos.into_iter().map(Into::into).collect();
            let mut ledger_typed = ProjectionLedger::new();
            if let Some(raw_l) = ledger_raw {
                let parsed: ProjectionLedgerInput =
                    serde_json::from_str(&raw_l).map_err(|err| {
                        Error::validation(
                            "INVALID_PROJECTION_LEDGER",
                            format!("invalid ProjectionLedger: {err}"),
                        )
                    })?;
                let records = match parsed {
                    ProjectionLedgerInput::Object { records } => records,
                    ProjectionLedgerInput::Array(records) => records,
                };
                for rec in records {
                    ledger_typed.record_projection(rec);
                }
            }
            let policy = match policy_str.as_str() {
                "fork_branch" | "ForkBranch" => ConflictPolicy::ForkBranch,
                "strict_linear" | "StrictLinear" => ConflictPolicy::StrictLinear,
                other => {
                    return Err(Error::validation(
                        "INVALID_CONFLICT_POLICY",
                        format!("unknown conflict_policy '{other}'"),
                    ));
                }
            };
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let plan = guard
                .engine
                .plan_delta_sync(&parsed, &snaps, &ledger_typed, policy)?;
            Ok(sync_plan_to_value(&plan))
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, options=None))]
    fn traverse_active_branch(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let opts: TraverseOptionsInput = match opts_raw {
                Some(raw_o) => serde_json::from_str(&raw_o).map_err(|err| {
                    Error::validation(
                        "INVALID_TRAVERSE_OPTIONS",
                        format!("invalid traverse options: {err}"),
                    )
                })?,
                None => TraverseOptionsInput::default(),
            };
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let view = guard.engine.traverse_active_branch(
                &parsed,
                opts.stream_id.as_deref(),
                opts.apply_context_edits,
                opts.follow_logical_parents,
            )?;
            Ok(active_branch_to_value(&view))
        })?;
        return_json(py, out)
    }

    fn list_streams(&self, py: Python<'_>, session: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            to_json_val(&guard.engine.list_streams(&parsed), "ExecutionStream[]")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, stream_id=None))]
    fn query_transcript(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        stream_id: Option<String>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let res = guard
                .engine
                .query_transcript(&parsed, stream_id.as_deref())?;
            to_json_val(&res, "TranscriptQueryResult")
        })?;
        return_json(py, out)
    }

    fn extract_permission_events(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            to_json_val(
                &guard.engine.extract_permission_events(&parsed),
                "PermissionEventEntry[]",
            )
        })?;
        return_json(py, out)
    }

    fn filter_entries(
        &self,
        py: Python<'_>,
        entries: &Bound<'_, PyAny>,
        trilean_predicate: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let entries_raw = py_input_to_json_str(
            entries,
            "entries",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let pred_val = py_to_json_default(trilean_predicate, "trilean_predicate")
            .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let typed_entries: Vec<SessionEntry> =
                serde_json::from_str(&entries_raw).map_err(|err| {
                    Error::validation("INVALID_ENTRIES", format!("invalid entries: {err}"))
                })?;
            let guard = self.read_inner()?;
            let matched = guard.engine.filter_entries(&typed_entries, &pred_val)?;
            to_json_val(&matched, "SessionEntry[]")
        })?;
        return_json(py, out)
    }

    fn diff_sessions(
        &self,
        py: Python<'_>,
        left: &Bound<'_, PyAny>,
        right: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let left_raw = py_input_to_json_str(
            left,
            "left",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let right_raw = py_input_to_json_str(
            right,
            "right",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let l = guard.engine.parse_session(&left_raw)?;
            let r = guard.engine.parse_session(&right_raw)?;
            let diff = guard.engine.diff_sessions(&l, &r);
            to_json_val(&diff, "SessionDiff")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, options=None))]
    fn build_handoff(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let opts = match opts_raw {
                Some(raw_o) => {
                    let dto: HandoffOptionsInput = serde_json::from_str(&raw_o).map_err(|err| {
                        Error::validation(
                            "INVALID_HANDOFF_OPTIONS",
                            format!("invalid HandoffOptions: {err}"),
                        )
                    })?;
                    let mut h = HandoffOptions::default();
                    if let Some(target) = dto.target_harness {
                        h.target_harness = Some(HarnessName::parse(target)?);
                    }
                    if dto.stream_id.is_some() {
                        h.stream_id = dto.stream_id;
                    }
                    if let Some(m) = dto.max_entries {
                        h.max_entries = m;
                    }
                    if let Some(i) = dto.include_reasoning {
                        h.include_reasoning = i;
                    }
                    h
                }
                None => HandoffOptions::default(),
            };
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let bundle = guard.engine.build_handoff(&parsed, &opts)?;
            to_json_val(&bundle, "HandoffBundle")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session, options=None))]
    fn redact_session(
        &self,
        py: Python<'_>,
        session: &Bound<'_, PyAny>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let opts: RedactOptions = match opts_raw {
                Some(raw_o) => {
                    let dto: RedactOptionsInput = serde_json::from_str(&raw_o).map_err(|err| {
                        Error::validation(
                            "INVALID_REDACT_OPTIONS",
                            format!("invalid RedactOptions: {err}"),
                        )
                    })?;
                    dto.into()
                }
                None => RedactOptions::default(),
            };
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let (sanitized, summary) = guard.engine.redact_session(&parsed, &opts)?;
            Ok(json!({
                "session": sanitized,
                "summary": summary,
            }))
        })?;
        return_json(py, out)
    }

    fn stream_reader(&self, py: Python<'_>) -> PyResult<PyStreamFrameReader> {
        let limits = self.current_limits(py)?;
        Ok(PyStreamFrameReader {
            inner: StreamFrameReader::new(limits),
        })
    }

    // ── Profile B Native OS Operations ─────────────────────────────────────

    #[pyo3(signature = (harness_filter=None))]
    fn discover_sessions(
        &self,
        py: Python<'_>,
        harness_filter: Option<String>,
    ) -> PyResult<Py<PyAny>> {
        let out = detach_guarded(py, || {
            let filter = match harness_filter {
                Some(h) => Some(HarnessName::parse(h)?),
                None => None,
            };
            let guard = self.read_inner()?;
            let list = guard.engine.discover_sessions(filter.as_ref())?;
            to_json_val(&list, "DiscoveredSession[]")
        })?;
        return_json(py, out)
    }

    fn diagnose_environment(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let report = guard.engine.diagnose_environment()?;
            to_json_val(&report, "HealthReport")
        })?;
        return_json(py, out)
    }

    fn read_native_path(
        &self,
        py: Python<'_>,
        harness: String,
        path: String,
    ) -> PyResult<Py<PyAny>> {
        let out = detach_guarded(py, || {
            let h = HarnessName::parse(harness)?;
            let guard = self.read_inner()?;
            let decoded = guard.engine.read_native_path(&h, Path::new(&path))?;
            Ok(json!({
                "session": decoded.session,
                "incomplete_tail": decoded.incomplete_tail.map(incomplete_tail_to_value),
            }))
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (harness, session, target_path, options=None))]
    fn write_native_path(
        &self,
        py: Python<'_>,
        harness: String,
        session: &Bound<'_, PyAny>,
        target_path: String,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let raw = py_input_to_json_str(
            session,
            "session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let h = HarnessName::parse(harness)?;
            let guard = self.read_inner()?;
            let parsed = guard.engine.parse_session(&raw)?;
            let mut write_opts = AdapterWriteOptions::new(h.clone());
            if let Some(raw_o) = opts_raw {
                let dto: AdapterWriteOptionsInput =
                    serde_json::from_str(&raw_o).map_err(|err| {
                        Error::validation(
                            "INVALID_WRITE_OPTIONS",
                            format!("invalid AdapterWriteOptions: {err}"),
                        )
                    })?;
                if let Some(lower_dto) = dto.lower_options {
                    let lh = match &lower_dto.target_harness {
                        Some(th) => HarnessName::parse(th)?,
                        None => h.clone(),
                    };
                    write_opts.lower_options = build_lower_options(lh, lower_dto);
                }
                if let Some(v) = dto.dry_run {
                    write_opts.dry_run = v;
                }
                if let Some(v) = dto.create_backup {
                    write_opts.create_backup = v;
                }
                if let Some(ms) = dto.lock_wait_ms {
                    write_opts.lock_wait = Duration::from_millis(ms);
                }
                if let Some(v) = dto.prune_backups {
                    write_opts.prune_backups = v;
                }
            }
            let outcome = guard.engine.write_native_path(
                &h,
                &parsed,
                Path::new(&target_path),
                &write_opts,
            )?;
            to_json_val(&outcome, "AdapterWriteOutcome")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (source_harness, source_path, target_path, options))]
    fn convert_native_path(
        &self,
        py: Python<'_>,
        source_harness: String,
        source_path: String,
        target_path: Option<String>,
        options: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let opts_raw = py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let src = HarnessName::parse(source_harness)?;
            let dto: ConvertOptionsInput = serde_json::from_str(&opts_raw).map_err(|err| {
                Error::validation(
                    "INVALID_CONVERT_OPTIONS",
                    format!("invalid ConvertOptions: {err}"),
                )
            })?;
            let guard = self.read_inner()?;
            if dto.target_harness.trim().eq_ignore_ascii_case("canonical") {
                let decoded = guard
                    .engine
                    .read_native_path(&src, Path::new(&source_path))?;
                let (working, red_sum) = if let Some(redact_in) = dto.redact_options {
                    let (sanitized, summary) = guard
                        .engine
                        .redact_session(&decoded.session, &redact_in.into())?;
                    (sanitized, Some(summary))
                } else {
                    (decoded.session, None)
                };
                let canon_json = guard
                    .engine
                    .serialize_session(&working, SerializeFormat::Pretty)?;
                let dry_run = dto.dry_run.unwrap_or(false);
                if let Some(dest) = target_path.as_deref()
                    && !dry_run
                {
                    let dest_path = Path::new(dest);
                    let _lock = guard.engine.context().lock_backup.acquire_lock(
                        &working.session.id,
                        dest_path,
                        Duration::from_millis(250),
                    )?;
                    guard
                        .engine
                        .context()
                        .lock_backup
                        .check_dirty_journals(&[dest_path.to_path_buf()])?;
                    guard
                        .engine
                        .context()
                        .storage
                        .write_atomic(dest_path, canon_json.as_bytes())?;
                }
                return Ok(json!({
                    "source_harness": src,
                    "target_harness": "canonical",
                    "canonical_session": working,
                    "write_outcome": Value::Null,
                    "canonical_json": canon_json,
                    "redaction_summary": red_sum,
                    "incomplete_tail": decoded.incomplete_tail.map(incomplete_tail_to_value),
                    "dry_run": dry_run,
                }));
            }
            let opts = build_convert_options(dto)?;
            let outcome = guard.engine.convert_native_path(
                &src,
                Path::new(&source_path),
                target_path.as_deref().map(Path::new),
                &opts,
            )?;
            to_json_val(&outcome, "NativeConvertOutcome")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (canonical_path=None, initial_session=None, peers=None, options=None))]
    fn sync_once(
        &self,
        py: Python<'_>,
        canonical_path: Option<String>,
        initial_session: Option<&Bound<'_, PyAny>>,
        peers: Option<&Bound<'_, PyAny>>,
        options: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let init_raw = opt_py_input_to_json_str(
            initial_session,
            "initial_session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let peers_raw = opt_py_input_to_json_str(
            peers,
            "peers",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?
        .ok_or_else(|| {
            domain_err_to_pyerr(
                py,
                &Error::validation("MISSING_PEERS", "sync_once requires a 'peers' argument"),
            )
        })?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let init_session: Option<AgentSession> = match init_raw {
                Some(raw) => Some(guard.engine.parse_session(&raw)?),
                None => None,
            };
            let peer_dtos: Vec<PeerTargetInput> =
                serde_json::from_str(&peers_raw).map_err(|err| {
                    Error::validation("INVALID_PEERS", format!("invalid peers list: {err}"))
                })?;
            let mut peer_targets = Vec::with_capacity(peer_dtos.len());
            for p in peer_dtos {
                peer_targets.push(PeerTarget::new(HarnessName::parse(p.harness)?, p.path));
            }
            let opts = build_sync_options(opts_raw)?;
            let cancel = CancellationToken::new();
            let report = guard.engine.sync_once(
                canonical_path.as_deref().map(Path::new),
                init_session.as_ref(),
                &peer_targets,
                &opts,
                &cancel,
            )?;
            to_json_val(&report, "SyncReport")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (canonical_path=None, initial_session=None, peers=None, trigger=None))]
    fn sync_hook_event(
        &self,
        py: Python<'_>,
        canonical_path: Option<String>,
        initial_session: Option<&Bound<'_, PyAny>>,
        peers: Option<&Bound<'_, PyAny>>,
        trigger: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let init_raw = opt_py_input_to_json_str(
            initial_session,
            "initial_session",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let peers_raw = opt_py_input_to_json_str(
            peers,
            "peers",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?
        .ok_or_else(|| {
            domain_err_to_pyerr(
                py,
                &Error::validation(
                    "MISSING_PEERS",
                    "sync_hook_event requires a 'peers' argument",
                ),
            )
        })?;
        let trig_raw = opt_py_input_to_json_str(
            trigger,
            "trigger",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?
        .ok_or_else(|| {
            domain_err_to_pyerr(
                py,
                &Error::validation(
                    "MISSING_TRIGGER",
                    "sync_hook_event requires a 'trigger' argument",
                ),
            )
        })?;
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let init_session: Option<AgentSession> = match init_raw {
                Some(raw) => Some(guard.engine.parse_session(&raw)?),
                None => None,
            };
            let peer_dtos: Vec<PeerTargetInput> =
                serde_json::from_str(&peers_raw).map_err(|err| {
                    Error::validation("INVALID_PEERS", format!("invalid peers list: {err}"))
                })?;
            let mut peer_targets = Vec::with_capacity(peer_dtos.len());
            for p in peer_dtos {
                peer_targets.push(PeerTarget::new(HarnessName::parse(p.harness)?, p.path));
            }
            let trig_dto: HookSyncTriggerInput =
                serde_json::from_str(&trig_raw).map_err(|err| {
                    Error::validation(
                        "INVALID_HOOK_TRIGGER",
                        format!("invalid HookSyncTrigger: {err}"),
                    )
                })?;
            let mut trig = HookSyncTrigger::new(
                trig_dto.hook_event,
                HarnessName::parse(trig_dto.source_harness)?,
            );
            trig.source_path = trig_dto.source_path;
            if let Some(ms) = trig_dto.deadline_ms {
                trig.deadline = Duration::from_millis(ms);
            }
            let cancel = CancellationToken::new();
            let report = guard.engine.sync_hook_event(
                canonical_path.as_deref().map(Path::new),
                init_session.as_ref(),
                &peer_targets,
                &trig,
                &cancel,
            )?;
            to_json_val(&report, "SyncReport")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (canonical_path=None, peers=None, options=None, poll_interval_ms=50, max_cycles=1))]
    fn watch_sessions(
        &self,
        py: Python<'_>,
        canonical_path: Option<String>,
        peers: Option<&Bound<'_, PyAny>>,
        options: Option<&Bound<'_, PyAny>>,
        poll_interval_ms: u64,
        max_cycles: usize,
    ) -> PyResult<WatchEventIterator> {
        let limits = self.current_limits(py)?;
        let peers_raw = opt_py_input_to_json_str(
            peers,
            "peers",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?
        .ok_or_else(|| {
            domain_err_to_pyerr(
                py,
                &Error::validation(
                    "MISSING_PEERS",
                    "watch_sessions requires a 'peers' argument",
                ),
            )
        })?;
        let opts_raw = opt_py_input_to_json_str(
            options,
            "options",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;

        let (cycles, event_vals) = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let peer_dtos: Vec<PeerTargetInput> =
                serde_json::from_str(&peers_raw).map_err(|err| {
                    Error::validation("INVALID_PEERS", format!("invalid peers list: {err}"))
                })?;
            let mut peer_targets = Vec::with_capacity(peer_dtos.len());
            for p in peer_dtos {
                peer_targets.push(PeerTarget::new(HarnessName::parse(p.harness)?, p.path));
            }
            let opts = build_sync_options(opts_raw)?;
            let cancel = CancellationToken::new();
            let mut raw_events: Vec<SyncEvent> = Vec::new();
            let cycles = guard.engine.watch_sessions(
                canonical_path.as_deref().map(Path::new),
                &peer_targets,
                &opts,
                Duration::from_millis(poll_interval_ms),
                Some(max_cycles),
                &cancel,
                |ev| raw_events.push(ev),
            )?;
            let mut vals = Vec::with_capacity(raw_events.len());
            for ev in &raw_events {
                vals.push(to_json_val(ev, "SyncEvent")?);
            }
            Ok((cycles, vals))
        })?;
        Ok(WatchEventIterator {
            cycles,
            iter: event_vals.into_iter(),
        })
    }

    #[pyo3(signature = (session_id, targets, watermark_seq=None, manual=true))]
    fn create_backup(
        &self,
        py: Python<'_>,
        session_id: String,
        targets: &Bound<'_, PyAny>,
        watermark_seq: Option<u64>,
        manual: bool,
    ) -> PyResult<Py<PyAny>> {
        let limits = self.current_limits(py)?;
        let targets_raw = py_input_to_json_str(
            targets,
            "targets",
            limits.max_nesting_depth,
            limits.max_array_length,
        )
        .map_err(|o| outcome_to_pyerr(py, o))?;
        let out = detach_guarded(py, || {
            let target_dtos: Vec<BackupTargetSpecInput> = serde_json::from_str(&targets_raw)
                .map_err(|err| {
                    Error::validation(
                        "INVALID_BACKUP_TARGETS",
                        format!("invalid backup targets: {err}"),
                    )
                })?;
            let specs: Vec<BackupTargetSpec> = target_dtos
                .into_iter()
                .map(|t| BackupTargetSpec {
                    harness: t.harness,
                    original_path: t.original_path,
                })
                .collect();
            let guard = self.read_inner()?;
            let rec = guard
                .engine
                .create_backup(session_id, watermark_seq, specs, manual)?;
            to_json_val(&rec, "BackupRecord")
        })?;
        return_json(py, out)
    }

    fn verify_backup(&self, py: Python<'_>, backup_id: String) -> PyResult<Py<PyAny>> {
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let ver = guard.engine.verify_backup(&backup_id)?;
            to_json_val(&ver, "BackupVerification")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (backup_id, force=false))]
    fn rollback_backup(
        &self,
        py: Python<'_>,
        backup_id: String,
        force: bool,
    ) -> PyResult<Py<PyAny>> {
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let rec = guard.engine.rollback_backup(&backup_id, force)?;
            to_json_val(&rec, "BackupRecord")
        })?;
        return_json(py, out)
    }

    #[pyo3(signature = (session_id=None))]
    fn list_backups(&self, py: Python<'_>, session_id: Option<String>) -> PyResult<Py<PyAny>> {
        let out = detach_guarded(py, || {
            let guard = self.read_inner()?;
            let list = guard.engine.list_backups(session_id.as_deref())?;
            to_json_val(&list, "BackupRecord[]")
        })?;
        return_json(py, out)
    }

    fn prune_backups(&self, py: Python<'_>) -> PyResult<Vec<String>> {
        detach_guarded(py, || {
            let guard = self.read_inner()?;
            guard.engine.prune_backups()
        })
    }
}

impl Engine {
    fn read_inner(&self) -> Result<std::sync::RwLockReadGuard<'_, NativeEngineCore>, Error> {
        self.inner
            .read()
            .map_err(|_| Error::integrity("ENGINE_LOCK_POISONED", "engine read lock was poisoned"))
    }

    fn write_inner(&self) -> Result<std::sync::RwLockWriteGuard<'_, NativeEngineCore>, Error> {
        self.inner
            .write()
            .map_err(|_| Error::integrity("ENGINE_LOCK_POISONED", "engine write lock was poisoned"))
    }

    fn read_core(
        &self,
        py: Python<'_>,
    ) -> PyResult<std::sync::RwLockReadGuard<'_, NativeEngineCore>> {
        self.read_inner()
            .map_err(|err| domain_err_to_pyerr(py, &err))
    }

    fn current_limits(&self, py: Python<'_>) -> PyResult<ResourceLimits> {
        let guard = self.read_core(py)?;
        Ok(guard.limits.clone())
    }
}

#[pyfunction]
const fn json_schema_text() -> &'static str {
    SCHEMA_SESSION_TEXT
}

#[pyfunction]
const fn stream_schema_text() -> &'static str {
    SCHEMA_STREAM_TEXT
}

#[pyfunction]
const fn extension_schema_text() -> &'static str {
    SCHEMA_EXTENSION_TEXT
}

/// Pure-Rust Python extension module (`abi3-py311`) exposing Profile A ([`PortableEngine`],
/// [`StreamFrameReader`]) and Profile B ([`Engine`], [`WatchEventIterator`]) alongside typed
/// [`AgentSessionError`] exception subclasses.
#[pymodule(name = "agent_session")]
fn agent_session_module(py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add("__version__", env!("CARGO_PKG_VERSION"))?;
    m.add("__all__", PyList::new(py, PUBLIC_NAMES)?)?;

    m.add("AgentSessionError", py.get_type::<AgentSessionError>())?;
    m.add("ValidationError", py.get_type::<ValidationError>())?;
    m.add("CodecError", py.get_type::<CodecError>())?;
    m.add(
        "RequiredExtensionRefusal",
        py.get_type::<RequiredExtensionRefusal>(),
    )?;
    m.add(
        "StrictLosslessRefusal",
        py.get_type::<StrictLosslessRefusal>(),
    )?;
    m.add("ConflictError", py.get_type::<ConflictError>())?;
    m.add(
        "LockContentionDeferred",
        py.get_type::<LockContentionDeferred>(),
    )?;
    m.add("IoError", py.get_type::<IoError>())?;
    m.add(
        "IntegrityMismatchError",
        py.get_type::<IntegrityMismatchError>(),
    )?;
    m.add(
        "ResourceLimitExceeded",
        py.get_type::<ResourceLimitExceeded>(),
    )?;

    m.add_class::<PortableEngine>()?;
    m.add_class::<Engine>()?;
    m.add_class::<PyStreamFrameReader>()?;
    m.add_class::<WatchEventIterator>()?;

    m.add_function(wrap_pyfunction!(json_schema_text, m)?)?;
    m.add_function(wrap_pyfunction!(stream_schema_text, m)?)?;
    m.add_function(wrap_pyfunction!(extension_schema_text, m)?)?;
    Ok(())
}
