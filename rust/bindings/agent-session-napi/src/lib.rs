//! Pure-Rust Node-API (`napi-rs`) native bindings for Agent Session Profile B operations.
//!
//! Exposes [`NativeEngine`], [`NativeStreamFrameReader`], and convenience functions covering
//! native discovery, environment diagnostics, delta sync, cooperative bounded watch polling,
//! checksum-verified backups/rollback, and full Profile A validation/conversion parity.
//!
//! Host safety guarantees: installs zero OS signal handlers, performs zero `process::exit` or
//! `abort` calls, and catches any unexpected panic across N-API boundaries into structured
//! `AGENT_SESSION_ERROR::` error payloads.

// Localized allowance strictly for `#[napi]` macro-generated FFI glue; zero manual `unsafe`
// blocks are permitted in this crate.
#![allow(unsafe_code)]
#![deny(missing_docs)]

use agent_session::{
    ActiveBranchView, AdapterWriteOptions, AgentSession, BackupRetentionPolicy, BackupTargetSpec,
    BuiltinHarness, CancellationToken, ConflictPolicy, ConvertOptions, Engine, EnvSnapshot, Error,
    ErrorKind, HandoffOptions, HarnessExtensionManifest, HarnessName, HookSyncTrigger,
    IncompleteTail, LowerOptions, NativeSessionPayload, PeerSnapshot, PeerTarget, ProjectionLedger,
    ProjectionRecord, RedactOptions, RedactionPatternBundle, ResourceLimits, SchemaValidateOptions,
    SerializeFormat, SessionEntry, StreamFrameReader, SyncAction, SyncEvent, SyncOptions,
    TunnelEncoding, TunnelPolicy,
};

use napi_derive::napi;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::any::Any;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use std::time::Duration;

const ERROR_PREFIX: &str = "AGENT_SESSION_ERROR::";

#[derive(Serialize)]
struct NapiErrorEnvelope<'a> {
    code: &'a str,
    kind: ErrorKind,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<&'a str>,
    recoverable: bool,
}

fn encode_error_reason(
    code: &str,
    kind: ErrorKind,
    message: &str,
    path: Option<&str>,
    recoverable: bool,
) -> napi::Error {
    let envelope = NapiErrorEnvelope {
        code,
        kind,
        message,
        path,
        recoverable,
    };
    let payload = serde_json::to_string(&envelope).unwrap_or_else(|_| {
        r#"{"code":"NAPI_ERROR_SERIALIZE","kind":"codec_error","message":"failed serializing error envelope","recoverable":false}"#.to_owned()
    });
    napi::Error::from_reason(format!("{ERROR_PREFIX}{payload}"))
}

fn to_napi_err(err: &Error) -> napi::Error {
    encode_error_reason(
        err.code,
        err.kind,
        &err.message,
        err.path.as_deref(),
        err.recoverable,
    )
}

fn panic_to_napi_err(payload: Box<dyn Any + Send>) -> napi::Error {
    let msg = if let Some(s) = payload.downcast_ref::<&'static str>() {
        (*s).to_owned()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "unexpected internal panic inside agent-session-napi".to_owned()
    };
    encode_error_reason("INTERNAL_PANIC", ErrorKind::CodecError, &msg, None, false)
}

fn guarded<T>(f: impl FnOnce() -> Result<T, Error>) -> napi::Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(Ok(val)) => Ok(val),
        Ok(Err(err)) => Err(to_napi_err(&err)),
        Err(payload) => Err(panic_to_napi_err(payload)),
    }
}

fn to_json_value<T: Serialize>(value: &T, label: &str) -> Result<Value, Error> {
    serde_json::to_value(value).map_err(|err| {
        Error::codec(
            "NAPI_SERIALIZE_ERROR",
            format!("failed serializing {label}: {err}"),
        )
    })
}

fn json_input_to_str(input: &Value, label: &str) -> Result<String, Error> {
    if input.is_null() {
        return Err(Error::validation(
            "INVALID_INPUT",
            format!("{label} must be a JSON string, object, or array (got null)"),
        ));
    }
    if let Some(s) = input.as_str() {
        return Ok(s.to_owned());
    }
    serde_json::to_string(input).map_err(|err| {
        Error::codec(
            "NAPI_INPUT_SERIALIZE",
            format!("failed serializing {label}: {err}"),
        )
    })
}

fn opt_json_input_to_str(input: Option<&Value>, label: &str) -> Result<Option<String>, Error> {
    match input {
        None => Ok(None),
        Some(v) if v.is_null() => Ok(None),
        Some(other) => json_input_to_str(other, label).map(Some),
    }
}

fn parse_from_input<T: for<'de> Deserialize<'de>>(input: &Value, label: &str) -> Result<T, Error> {
    if let Some(s) = input.as_str() {
        serde_json::from_str(s).map_err(|err| {
            Error::validation(
                "INVALID_JSON_INPUT",
                format!("invalid {label} JSON string: {err}"),
            )
        })
    } else {
        serde_json::from_value(input.clone()).map_err(|err| {
            Error::validation(
                "INVALID_JSON_INPUT",
                format!("invalid {label} value: {err}"),
            )
        })
    }
}

fn parse_value_input(input: &Value, label: &str) -> Result<Value, Error> {
    if let Some(s) = input.as_str() {
        serde_json::from_str(s).map_err(|err| {
            Error::validation(
                "INVALID_JSON_INPUT",
                format!("invalid {label} JSON string: {err}"),
            )
        })
    } else {
        Ok(input.clone())
    }
}

#[derive(Debug, Default, Deserialize)]
struct EngineOptionsInput {
    #[serde(default, alias = "stateRoot")]
    state_root: Option<PathBuf>,
    #[serde(default, alias = "searchRoots")]
    search_roots: Option<BTreeMap<String, Vec<PathBuf>>>,
    #[serde(default)]
    env: Option<BTreeMap<String, String>>,
    #[serde(default, alias = "retentionPolicy")]
    retention_policy: Option<BackupRetentionPolicyInput>,
    #[serde(default)]
    limits: Option<ResourceLimits>,
}

#[derive(Debug, Default, Deserialize)]
struct BackupRetentionPolicyInput {
    #[serde(default, alias = "maxBackupsPerSession")]
    max_backups_per_session: Option<usize>,
    #[serde(default, alias = "maxBackupAgeSecs")]
    max_backup_age_secs: Option<u64>,
    #[serde(default, alias = "maxBackupBytes")]
    max_backup_bytes: Option<u64>,
}

impl From<BackupRetentionPolicyInput> for BackupRetentionPolicy {
    fn from(input: BackupRetentionPolicyInput) -> Self {
        let mut policy = Self::default();
        if input.max_backups_per_session.is_some() {
            policy.max_backups_per_session = input.max_backups_per_session;
        }
        if input.max_backup_age_secs.is_some() {
            policy.max_backup_age_secs = input.max_backup_age_secs;
        }
        if input.max_backup_bytes.is_some() {
            policy.max_backup_bytes = input.max_backup_bytes;
        }
        policy
    }
}

#[derive(Debug, Default, Deserialize)]
struct SchemaValidateOptionsInput {
    #[serde(default, alias = "allowUnresolvedOptionalExtensions")]
    allow_unresolved_optional_extensions: Option<bool>,
    #[serde(default, alias = "allowUnknownRequiredExtensions")]
    allow_unknown_required_extensions: Option<bool>,
}

impl From<SchemaValidateOptionsInput> for SchemaValidateOptions {
    fn from(input: SchemaValidateOptionsInput) -> Self {
        let mut opts = Self::strict();
        if let Some(allow) = input.allow_unresolved_optional_extensions {
            opts = opts.with_allow_unresolved_optional_extensions(allow);
        }
        if let Some(allow) = input.allow_unknown_required_extensions {
            opts = opts.with_allow_unknown_required_extensions(allow);
        }
        opts
    }
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SerializeFormatInput {
    Compact,
    Pretty,
    #[serde(alias = "canonical_rfc8785", alias = "canonicalRfc8785")]
    Canonical,
}

impl From<SerializeFormatInput> for SerializeFormat {
    fn from(value: SerializeFormatInput) -> Self {
        match value {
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
    fn from(value: TunnelPolicyInput) -> Self {
        match value {
            TunnelPolicyInput::Auto => Self::Auto,
            TunnelPolicyInput::Force => Self::Force,
            TunnelPolicyInput::Disabled => Self::Disabled,
        }
    }
}

#[derive(Debug, Deserialize)]
struct ConvertOptionsInput {
    #[serde(alias = "targetHarness")]
    target_harness: String,
    #[serde(default, alias = "tunnelPolicy")]
    tunnel_policy: Option<TunnelPolicyInput>,
    #[serde(default, alias = "strictLossless")]
    strict_lossless: Option<bool>,
    #[serde(default, alias = "allowUnknownRequiredExtensions")]
    allow_unknown_required_extensions: Option<bool>,
    #[serde(default, alias = "redactOptions")]
    redact_options: Option<RedactOptionsInput>,
    #[serde(default, alias = "dryRun")]
    dry_run: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct RedactOptionsInput {
    #[serde(default, alias = "redactSecrets")]
    redact_secrets: Option<bool>,
    #[serde(default, alias = "redactHomePaths")]
    redact_home_paths: Option<bool>,
    #[serde(default, alias = "stripCryptoReasoning")]
    strip_crypto_reasoning: Option<bool>,
    #[serde(default, alias = "stripRawOrigins")]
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

#[derive(Debug, Default, Deserialize)]
struct LowerOptionsInput {
    #[serde(default, alias = "targetHarness")]
    target_harness: Option<String>,
    #[serde(default, alias = "tunnelPolicy")]
    tunnel_policy: Option<TunnelPolicyInput>,
    #[serde(default, alias = "tunnelEncoding")]
    tunnel_encoding: Option<TunnelEncoding>,
    #[serde(default, alias = "strictLossless")]
    strict_lossless: Option<bool>,
    #[serde(default, alias = "allowUnknownRequiredExtensions")]
    allow_unknown_required_extensions: Option<bool>,
    #[serde(default, alias = "dryRun")]
    dry_run: Option<bool>,
    #[serde(default, alias = "createdAt")]
    created_at: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct AdapterWriteOptionsInput {
    #[serde(default, alias = "lowerOptions")]
    lower_options: Option<LowerOptionsInput>,
    #[serde(default, alias = "dryRun")]
    dry_run: Option<bool>,
    #[serde(default, alias = "createBackup")]
    create_backup: Option<bool>,
    #[serde(default, alias = "lockWaitMs")]
    lock_wait_ms: Option<u64>,
    #[serde(default, alias = "pruneBackups")]
    prune_backups: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct SyncOptionsInput {
    #[serde(default, alias = "dryRun")]
    dry_run: Option<bool>,
    #[serde(default, alias = "conflictPolicy")]
    conflict_policy: Option<ConflictPolicyInput>,
    #[serde(default, alias = "tunnelPolicy")]
    tunnel_policy: Option<TunnelPolicyInput>,
    #[serde(default, alias = "strictLossless")]
    strict_lossless: Option<bool>,
    #[serde(default, alias = "lockWaitMs")]
    lock_wait_ms: Option<u64>,
    #[serde(default, alias = "deadlineMs")]
    deadline_ms: Option<u64>,
    #[serde(default, alias = "createBackup")]
    create_backup: Option<bool>,
    #[serde(default, alias = "pruneBackups")]
    prune_backups: Option<bool>,
    #[serde(default, alias = "deferOnLockContention")]
    defer_on_lock_contention: Option<bool>,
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
    fn from(value: ConflictPolicyInput) -> Self {
        match value {
            ConflictPolicyInput::ForkBranch | ConflictPolicyInput::ForkBranchPascal => {
                Self::ForkBranch
            }
            ConflictPolicyInput::StrictLinear | ConflictPolicyInput::StrictLinearPascal => {
                Self::StrictLinear
            }
        }
    }
}

#[derive(Debug, Deserialize)]
struct HookSyncTriggerInput {
    #[serde(alias = "hookEvent")]
    hook_event: String,
    #[serde(alias = "sourceHarness")]
    source_harness: String,
    #[serde(default, alias = "sourcePath")]
    source_path: Option<PathBuf>,
    #[serde(default, alias = "deadlineMs")]
    deadline_ms: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct HandoffOptionsInput {
    #[serde(default, alias = "targetHarness")]
    target_harness: Option<String>,
    #[serde(default, alias = "streamId")]
    stream_id: Option<String>,
    #[serde(default, alias = "maxEntries")]
    max_entries: Option<usize>,
    #[serde(default, alias = "includeReasoning")]
    include_reasoning: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct TraverseOptionsInput {
    #[serde(default, alias = "streamId")]
    stream_id: Option<String>,
    #[serde(default = "default_true", alias = "applyContextEdits")]
    apply_context_edits: bool,
    #[serde(default, alias = "followLogicalParents")]
    follow_logical_parents: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Deserialize)]
struct PeerSnapshotInput {
    harness: HarnessName,
    #[serde(default, alias = "observedCursor")]
    observed_cursor: agent_session::SyncCursor,
    #[serde(default, alias = "observedRowCount")]
    observed_row_count: Option<u64>,
    #[serde(default, alias = "observedFirstRowId")]
    observed_first_row_id: Option<agent_session::NativeRowId>,
    #[serde(default, alias = "observedFirstRowHash")]
    observed_first_row_hash: Option<String>,
    #[serde(default, alias = "inboundEntries")]
    inbound_entries: Vec<SessionEntry>,
    #[serde(default, alias = "baseCanonicalEntryId")]
    base_canonical_entry_id: Option<String>,
    #[serde(alias = "observedAt")]
    observed_at: String,
}

impl From<PeerSnapshotInput> for PeerSnapshot {
    fn from(input: PeerSnapshotInput) -> Self {
        Self {
            harness: input.harness,
            observed_cursor: input.observed_cursor,
            observed_row_count: input.observed_row_count,
            observed_first_row_id: input.observed_first_row_id,
            observed_first_row_hash: input.observed_first_row_hash,
            inbound_entries: input.inbound_entries,
            base_canonical_entry_id: input.base_canonical_entry_id,
            observed_at: input.observed_at,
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
    #[serde(alias = "originalPath", alias = "path")]
    original_path: PathBuf,
}

fn build_engine(options: Option<&Value>) -> Result<Engine, Error> {
    let mut builder = Engine::builder();
    if let Some(raw_opts) = options
        && !raw_opts.is_null()
    {
        let parsed: EngineOptionsInput = parse_from_input(raw_opts, "engineOptions")?;
        if let Some(root) = parsed.state_root {
            builder = builder.state_root(root);
        }
        if let Some(roots_map) = parsed.search_roots {
            let mut typed = BTreeMap::new();
            for (k, v) in roots_map {
                typed.insert(HarnessName::parse(k)?, v);
            }
            builder = builder.with_search_roots(typed);
        }
        if let Some(env_map) = parsed.env {
            let mut snap = EnvSnapshot::empty();
            for (k, v) in env_map {
                snap = snap.with_var(k, v);
            }
            builder = builder.with_env_snapshot(snap);
        }
        if let Some(policy) = parsed.retention_policy {
            builder = builder.with_retention_policy(policy.into());
        }
        if let Some(limits) = parsed.limits {
            builder = builder.with_limits(limits);
        }
    }
    Ok(builder.build())
}

fn build_convert_options(input: ConvertOptionsInput) -> Result<ConvertOptions, Error> {
    let target_harness = HarnessName::parse(input.target_harness)?;
    let mut opts = ConvertOptions::new(target_harness);
    if let Some(tp) = input.tunnel_policy {
        opts.tunnel_policy = tp.into();
    }
    if let Some(strict) = input.strict_lossless {
        opts.strict_lossless = strict;
    }
    if let Some(allow_req) = input.allow_unknown_required_extensions {
        opts.allow_unknown_required_extensions = allow_req;
    }
    if let Some(redact) = input.redact_options {
        opts.redact_options = Some(redact.into());
    }
    if let Some(dry) = input.dry_run {
        opts.dry_run = dry;
    }
    Ok(opts)
}

fn build_lower_options(harness: HarnessName, input: LowerOptionsInput) -> LowerOptions {
    let mut opts = LowerOptions::new(harness);
    if let Some(strict) = input.strict_lossless {
        opts.strict_lossless = strict;
    }
    if let Some(tp) = input.tunnel_policy {
        opts.tunnel_policy = tp.into();
    }
    if let Some(enc) = input.tunnel_encoding {
        opts.tunnel_encoding = enc;
    }
    if let Some(allow_req) = input.allow_unknown_required_extensions {
        opts.allow_unknown_required_extensions = allow_req;
    }
    if let Some(dry) = input.dry_run {
        opts.dry_run = dry;
    }
    if let Some(ts) = input.created_at {
        opts.created_at = Some(ts);
    }
    opts
}

fn build_sync_options(input: Option<&Value>) -> Result<SyncOptions, Error> {
    let mut opts = SyncOptions::default();
    if let Some(raw) = opt_json_input_to_str(input, "syncOptions")? {
        let dto: SyncOptionsInput = serde_json::from_str(&raw).map_err(|err| {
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

fn sync_plan_to_value(plan: &agent_session::SyncPlan) -> Result<Value, Error> {
    let mut actions = Vec::with_capacity(plan.actions.len());
    for action in &plan.actions {
        let item = match action {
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
        };
        actions.push(item);
    }
    Ok(json!({
        "actions": actions,
        "echoed_suppressed": plan.echoed_suppressed,
        "is_noop": plan.is_noop,
    }))
}

fn active_branch_to_value(view: &ActiveBranchView) -> Result<Value, Error> {
    to_json_value(
        &json!({
            "stream": view.stream,
            "entries": view.entries,
            "omitted_entry_ids": view.omitted_entry_ids,
            "replaced_entry_ids": view.replaced_entry_ids,
        }),
        "ActiveBranchView",
    )
}

/// Native Profile B Agent Session engine backed by pure-Rust file, SQLite WAL, `.jsonl.zst`, lock,
/// backup/rollback, delta-sync, and identity ports.
#[napi]
pub struct NativeEngine {
    engine: RwLock<Engine>,
}

#[napi]
impl NativeEngine {
    /// Constructs a new [`NativeEngine`] configured via optional JSON options (`stateRoot`,
    /// `searchRoots`, `env`, `retentionPolicy`, `limits`).
    #[napi(constructor)]
    pub fn new(options: Option<Value>) -> napi::Result<Self> {
        guarded(|| {
            let engine = build_engine(options.as_ref())?;
            Ok(Self {
                engine: RwLock::new(engine),
            })
        })
    }

    fn read_engine(&self) -> Result<std::sync::RwLockReadGuard<'_, Engine>, Error> {
        self.engine
            .read()
            .map_err(|_| Error::integrity("ENGINE_LOCK_POISONED", "engine read lock was poisoned"))
    }

    fn write_engine(&self) -> Result<std::sync::RwLockWriteGuard<'_, Engine>, Error> {
        self.engine
            .write()
            .map_err(|_| Error::integrity("ENGINE_LOCK_POISONED", "engine write lock was poisoned"))
    }

    /// Returns the configured `<state_root>` directory holding locks, ledgers, and backup journals.
    #[napi(getter)]
    pub fn state_root(&self) -> napi::Result<String> {
        guarded(|| {
            let engine = self.read_engine()?;
            Ok(engine.state_root().display().to_string())
        })
    }

    /// Parses and bounds-checks a canonical `AgentSession` document, returning it as plain JSON.
    #[napi]
    pub fn parse_session(&self, input: Value) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&input, "session")?;
            let engine = self.read_engine()?;
            let session = engine.parse_session(&raw)?;
            to_json_value(&session, "AgentSession")
        })
    }

    /// Parses and bounds-checks a single complete JSONL `StreamFrame` line.
    #[napi]
    pub fn parse_stream_frame(&self, line: String) -> napi::Result<Value> {
        guarded(|| {
            let engine = self.read_engine()?;
            let frame = engine.parse_stream_frame(&line)?;
            to_json_value(&frame, "StreamFrame")
        })
    }

    /// Serializes a canonical `AgentSession` into `"compact"`, `"pretty"`, or `"canonical"` RFC 8785 JSON.
    #[napi]
    pub fn serialize_session(&self, session: Value, format: Option<Value>) -> napi::Result<String> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            let fmt = match opt_json_input_to_str(format.as_ref(), "format")? {
                Some(f) => {
                    let quoted = serde_json::to_string(&f).unwrap_or_else(|_| "\"pretty\"".into());
                    serde_json::from_str::<SerializeFormatInput>(&quoted).map_err(|err| {
                        Error::validation(
                            "INVALID_SERIALIZE_FORMAT",
                            format!("unsupported serialize format '{f}': {err}"),
                        )
                    })?
                }
                None => SerializeFormatInput::Pretty,
            };
            engine.serialize_session(&parsed, fmt.into())
        })
    }

    /// Validates an `AgentSession` document offline against Pass 1 core and Pass 2 manifest schemas.
    #[napi]
    pub fn validate_session(&self, document: Value, options: Option<Value>) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&document, "document")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            let opts: SchemaValidateOptions =
                match opt_json_input_to_str(options.as_ref(), "options")? {
                    Some(raw_opts) => {
                        let dto: SchemaValidateOptionsInput = serde_json::from_str(&raw_opts)
                            .map_err(|err| {
                                Error::validation(
                                    "INVALID_VALIDATE_OPTIONS",
                                    format!("invalid validate options: {err}"),
                                )
                            })?;
                        dto.into()
                    }
                    None => SchemaValidateOptions::strict(),
                };
            engine.validate_session(&parsed, &opts)?;
            Ok(json!({
                "valid": true,
                "spec_version": parsed.spec_version,
                "session_id": parsed.session.id,
                "source_harness": parsed.session.origin.harness,
                "stream_count": parsed.streams.len(),
                "entry_count": parsed.entries.len(),
                "optional_unknown_extensions": Vec::<String>::new(),
            }))
        })
    }

    /// Validates a standalone `HarnessExtensionManifest` offline.
    #[napi]
    pub fn validate_manifest(&self, manifest: Value) -> napi::Result<Value> {
        guarded(|| {
            let val = parse_value_input(&manifest, "manifest")?;
            let engine = self.read_engine()?;
            let parsed = engine.validate_manifest(&val)?;
            to_json_value(&parsed, "HarnessExtensionManifest")
        })
    }

    /// Registers a validated `HarnessExtensionManifest` offline on this engine instance.
    #[napi]
    pub fn register_manifest(
        &self,
        manifest: Value,
        alias_uri: Option<String>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let val = parse_value_input(&manifest, "manifest")?;
            let parsed: HarnessExtensionManifest = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_EXTENSION_MANIFEST",
                    format!("invalid HarnessExtensionManifest: {err}"),
                )
            })?;
            let mut engine = self.write_engine()?;
            engine.register_manifest(alias_uri.as_deref(), parsed.clone())?;
            to_json_value(&parsed, "HarnessExtensionManifest")
        })
    }

    /// Stages a declarative `ExaDev/crossmap` mapping spec under `specUri` offline.
    #[napi]
    pub fn register_declarative_mapper(
        &self,
        spec_uri: String,
        crosswalk_spec: Value,
    ) -> napi::Result<()> {
        guarded(|| {
            let spec_val = parse_value_input(&crosswalk_spec, "crosswalkSpec")?;
            let mut engine = self.write_engine()?;
            engine.register_declarative_mapper(spec_uri, spec_val)
        })
    }

    /// Appends a custom `RedactionPatternBundle` or array of `RedactionRule`s to the engine sanitizer.
    #[napi]
    pub fn register_redaction_bundle(&self, bundle: Value) -> napi::Result<()> {
        guarded(|| {
            let val = parse_value_input(&bundle, "bundle")?;
            let bundle_typed: RedactionPatternBundle = if val.is_array() {
                let rules: Vec<agent_session::RedactionRule> = serde_json::from_value(val)
                    .map_err(|err| {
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
            let mut engine = self.write_engine()?;
            engine.register_redaction_bundle(&bundle_typed)
        })
    }

    /// Decodes an in-memory `NativeSessionPayload` bundle into canonical `AgentSession` IR.
    #[napi]
    pub fn decode_native(&self, payload: Value) -> napi::Result<Value> {
        guarded(|| {
            let native: NativeSessionPayload = parse_from_input(&payload, "payload")?;
            let engine = self.read_engine()?;
            let decoded = engine.decode_native(&native)?;
            let tail = decoded.incomplete_tail.map(|t| {
                json!({
                    "offset": t.offset,
                    "buffered_bytes": t.buffered_bytes,
                })
            });
            Ok(json!({
                "session": decoded.session,
                "incomplete_tail": tail,
            }))
        })
    }

    /// Encodes a canonical `AgentSession` into an in-memory `NativeSessionPayload` for `targetHarness`.
    #[napi]
    pub fn encode_native(
        &self,
        session: Value,
        target_harness: String,
        options: Option<Value>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed_session = engine.parse_session(&raw)?;
            let target = BuiltinHarness::from_str_opt(&target_harness).ok_or_else(|| {
                Error::validation(
                    "INVALID_TARGET_HARNESS",
                    format!("unsupported built-in harness '{target_harness}'"),
                )
            })?;
            let harness_name = HarnessName::Builtin(target);
            let lower_opts = match opt_json_input_to_str(options.as_ref(), "options")? {
                Some(raw_opts) => {
                    let dto: LowerOptionsInput =
                        serde_json::from_str(&raw_opts).map_err(|err| {
                            Error::validation(
                                "INVALID_LOWER_OPTIONS",
                                format!("invalid LowerOptions: {err}"),
                            )
                        })?;
                    build_lower_options(harness_name, dto)
                }
                None => LowerOptions::new(harness_name),
            };
            let encoded = engine.encode_native(&parsed_session, target, &lower_opts)?;
            Ok(json!({
                "native": encoded.native,
                "fidelity_report": encoded.fidelity_report,
            }))
        })
    }

    /// Enforces `required: true` extensions, applies optional redaction, and converts an `AgentSession`
    /// in memory per `ConvertOptions`.
    #[napi]
    pub fn convert_session(&self, session: Value, options: Value) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let opts_input: ConvertOptionsInput = parse_from_input(&options, "convertOptions")?;
            let opts = build_convert_options(opts_input)?;
            let engine = self.read_engine()?;
            let parsed_session = engine.parse_session(&raw)?;
            let out = engine.convert_session(&parsed_session, &opts)?;
            Ok(json!({
                "native": out.payload,
                "canonical_session": out.canonical_session,
                "fidelity_report": out.fidelity_report,
                "redaction_summary": out.redaction_summary,
                "dry_run": out.dry_run,
            }))
        })
    }

    /// Computes an echo-suppressed bidirectional delta synchronization plan in memory.
    #[napi]
    pub fn plan_delta_sync(
        &self,
        canonical: Value,
        peers: Value,
        ledger: Option<Value>,
        conflict_policy: Option<String>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&canonical, "canonical")?;
            let engine = self.read_engine()?;
            let parsed_session = engine.parse_session(&raw)?;
            let peer_dtos: Vec<PeerSnapshotInput> = parse_from_input(&peers, "peers")?;
            let peer_snaps: Vec<PeerSnapshot> = peer_dtos.into_iter().map(Into::into).collect();
            let mut ledger_typed = ProjectionLedger::new();
            if let Some(raw_ledger) = opt_json_input_to_str(ledger.as_ref(), "ledger")? {
                let parsed_ledger: ProjectionLedgerInput = serde_json::from_str(&raw_ledger)
                    .map_err(|err| {
                        Error::validation(
                            "INVALID_PROJECTION_LEDGER",
                            format!("invalid ProjectionLedger: {err}"),
                        )
                    })?;
                let records = match parsed_ledger {
                    ProjectionLedgerInput::Object { records } => records,
                    ProjectionLedgerInput::Array(records) => records,
                };
                for rec in records {
                    ledger_typed.record_projection(rec);
                }
            }
            let policy = match conflict_policy.as_deref() {
                None => ConflictPolicy::ForkBranch,
                Some("fork_branch" | "ForkBranch") => ConflictPolicy::ForkBranch,
                Some("strict_linear" | "StrictLinear") => ConflictPolicy::StrictLinear,
                Some(other) => {
                    return Err(Error::validation(
                        "INVALID_CONFLICT_POLICY",
                        format!("unknown conflict policy '{other}'"),
                    ));
                }
            };
            let plan =
                engine.plan_delta_sync(&parsed_session, &peer_snaps, &ledger_typed, policy)?;
            sync_plan_to_value(&plan)
        })
    }

    /// Resolves root-to-leaf canonical entries along the active or selected stream lineage.
    #[napi]
    pub fn traverse_active_branch(
        &self,
        session: Value,
        options: Option<Value>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            let opts: TraverseOptionsInput =
                match opt_json_input_to_str(options.as_ref(), "options")? {
                    Some(raw_opts) => serde_json::from_str(&raw_opts).map_err(|err| {
                        Error::validation(
                            "INVALID_TRAVERSE_OPTIONS",
                            format!("invalid traverse options: {err}"),
                        )
                    })?,
                    None => TraverseOptionsInput::default(),
                };
            let view = engine.traverse_active_branch(
                &parsed,
                opts.stream_id.as_deref(),
                opts.apply_context_edits,
                opts.follow_logical_parents,
            )?;
            active_branch_to_value(&view)
        })
    }

    /// Lists declared `ExecutionStream` records from a session document.
    #[napi]
    pub fn list_streams(&self, session: Value) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            to_json_value(&engine.list_streams(&parsed), "ExecutionStream[]")
        })
    }

    /// Extracts latest user turn, per-turn tools, and tool outcomes across all harnesses.
    #[napi]
    pub fn query_transcript(
        &self,
        session: Value,
        stream_id: Option<String>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            let res = engine.query_transcript(&parsed, stream_id.as_deref())?;
            to_json_value(&res, "TranscriptQueryResult")
        })
    }

    /// Extracts all canonical `PermissionEventEntry` audit records in sequence order.
    #[napi]
    pub fn extract_permission_events(&self, session: Value) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            to_json_value(
                &engine.extract_permission_events(&parsed),
                "PermissionEventEntry[]",
            )
        })
    }

    /// Filters canonical `SessionEntry` objects using an `ExaDev/trilean` three-valued predicate tree.
    #[napi]
    pub fn filter_entries(&self, entries: Value, trilean_predicate: Value) -> napi::Result<Value> {
        guarded(|| {
            let entries_typed: Vec<SessionEntry> = parse_from_input(&entries, "entries")?;
            let pred_val = parse_value_input(&trilean_predicate, "trileanPredicate")?;
            let engine = self.read_engine()?;
            let matched = engine.filter_entries(&entries_typed, &pred_val)?;
            to_json_value(&matched, "SessionEntry[]")
        })
    }

    /// Computes a deterministic structural diff across two canonical `AgentSession` documents.
    #[napi]
    pub fn diff_sessions(&self, left: Value, right: Value) -> napi::Result<Value> {
        guarded(|| {
            let left_raw = json_input_to_str(&left, "left")?;
            let right_raw = json_input_to_str(&right, "right")?;
            let engine = self.read_engine()?;
            let left_parsed = engine.parse_session(&left_raw)?;
            let right_parsed = engine.parse_session(&right_raw)?;
            let diff = engine.diff_sessions(&left_parsed, &right_parsed);
            to_json_value(&diff, "SessionDiff")
        })
    }

    /// Builds a target-budgeted structured handoff bundle with predicted degradations.
    #[napi]
    pub fn build_handoff(&self, session: Value, options: Option<Value>) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            let opts = match opt_json_input_to_str(options.as_ref(), "options")? {
                Some(raw_opts) => {
                    let dto: HandoffOptionsInput =
                        serde_json::from_str(&raw_opts).map_err(|err| {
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
                    if let Some(max) = dto.max_entries {
                        h.max_entries = max;
                    }
                    if let Some(inc) = dto.include_reasoning {
                        h.include_reasoning = inc;
                    }
                    h
                }
                None => HandoffOptions::default(),
            };
            let bundle = engine.build_handoff(&parsed, &opts)?;
            to_json_value(&bundle, "HandoffBundle")
        })
    }

    /// Sanitizes secrets, home directory paths, and optional cryptographic/raw carriers cleanly.
    #[napi]
    pub fn redact_session(&self, session: Value, options: Option<Value>) -> napi::Result<Value> {
        guarded(|| {
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            let opts: RedactOptions = match opt_json_input_to_str(options.as_ref(), "options")? {
                Some(raw_opts) => {
                    let dto: RedactOptionsInput =
                        serde_json::from_str(&raw_opts).map_err(|err| {
                            Error::validation(
                                "INVALID_REDACT_OPTIONS",
                                format!("invalid RedactOptions: {err}"),
                            )
                        })?;
                    dto.into()
                }
                None => RedactOptions::default(),
            };
            let (sanitized, summary) = engine.redact_session(&parsed, &opts)?;
            Ok(json!({
                "session": sanitized,
                "summary": summary,
            }))
        })
    }

    // ── Profile B Native OS Operations ───────────────────────────────────────

    /// Discovers live sessions across all configured harness roots (optionally filtered by harness).
    #[napi]
    pub fn discover_sessions(&self, harness_filter: Option<String>) -> napi::Result<Value> {
        guarded(|| {
            let filter = match harness_filter {
                Some(h) => Some(HarnessName::parse(h)?),
                None => None,
            };
            let engine = self.read_engine()?;
            let list = engine.discover_sessions(filter.as_ref())?;
            to_json_value(&list, "DiscoveredSession[]")
        })
    }

    /// Audits configured search roots, `agent-shim` identity isolation, dirty journals, and backups.
    #[napi]
    pub fn diagnose_environment(&self) -> napi::Result<Value> {
        guarded(|| {
            let engine = self.read_engine()?;
            let report = engine.diagnose_environment()?;
            to_json_value(&report, "HealthReport")
        })
    }

    /// Reads and decodes a native session file, compressed rollout, or SQLite store on disk.
    #[napi]
    pub fn read_native_path(&self, harness: String, path: String) -> napi::Result<Value> {
        guarded(|| {
            let h = HarnessName::parse(harness)?;
            let engine = self.read_engine()?;
            let decoded = engine.read_native_path(&h, Path::new(&path))?;
            let tail = decoded.incomplete_tail.map(|t| {
                json!({
                    "offset": t.offset,
                    "buffered_bytes": t.buffered_bytes,
                })
            });
            Ok(json!({
                "session": decoded.session,
                "incomplete_tail": tail,
            }))
        })
    }

    /// Encodes and transactionally writes `session` into native harness storage at `targetPath`.
    #[napi]
    pub fn write_native_path(
        &self,
        harness: String,
        session: Value,
        target_path: String,
        options: Option<Value>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let h = HarnessName::parse(harness)?;
            let raw = json_input_to_str(&session, "session")?;
            let engine = self.read_engine()?;
            let parsed = engine.parse_session(&raw)?;
            let mut write_opts = AdapterWriteOptions::new(h.clone());
            if let Some(raw_opts) = opt_json_input_to_str(options.as_ref(), "writeOptions")? {
                let dto: AdapterWriteOptionsInput =
                    serde_json::from_str(&raw_opts).map_err(|err| {
                        Error::validation(
                            "INVALID_WRITE_OPTIONS",
                            format!("invalid AdapterWriteOptions: {err}"),
                        )
                    })?;
                if let Some(lower_dto) = dto.lower_options {
                    let lower_harness = match &lower_dto.target_harness {
                        Some(th) => HarnessName::parse(th)?,
                        None => h.clone(),
                    };
                    write_opts.lower_options = build_lower_options(lower_harness, lower_dto);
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
            let outcome =
                engine.write_native_path(&h, &parsed, Path::new(&target_path), &write_opts)?;
            to_json_value(&outcome, "AdapterWriteOutcome")
        })
    }

    /// Converts a native session file or store on disk targeting another native harness or `canonical`.
    #[napi]
    pub fn convert_native_path(
        &self,
        source_harness: String,
        source_path: String,
        target_path: Option<String>,
        options: Value,
    ) -> napi::Result<Value> {
        guarded(|| {
            let src = HarnessName::parse(source_harness)?;
            let opts_dto: ConvertOptionsInput = parse_from_input(&options, "convertOptions")?;
            let engine = self.read_engine()?;
            if opts_dto
                .target_harness
                .trim()
                .eq_ignore_ascii_case("canonical")
            {
                let decoded = engine.read_native_path(&src, Path::new(&source_path))?;
                let (working, red_sum) = if let Some(redact_in) = opts_dto.redact_options {
                    let (sanitized, summary) =
                        engine.redact_session(&decoded.session, &redact_in.into())?;
                    (sanitized, Some(summary))
                } else {
                    (decoded.session, None)
                };
                let canon_json = engine.serialize_session(&working, SerializeFormat::Pretty)?;
                let dry_run = opts_dto.dry_run.unwrap_or(false);
                if let Some(dest) = target_path.as_deref()
                    && !dry_run
                {
                    let dest_path = Path::new(dest);
                    let _lock = engine.context().lock_backup.acquire_lock(
                        &working.session.id,
                        dest_path,
                        Duration::from_millis(250),
                    )?;
                    engine
                        .context()
                        .lock_backup
                        .check_dirty_journals(&[dest_path.to_path_buf()])?;
                    engine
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
            let opts = build_convert_options(opts_dto)?;
            let outcome = engine.convert_native_path(
                &src,
                Path::new(&source_path),
                target_path.as_deref().map(Path::new),
                &opts,
            )?;
            to_json_value(&outcome, "NativeConvertOutcome")
        })
    }

    /// Executes one atomic, echo-free bidirectional delta synchronization sweep across `peers`.
    #[napi]
    pub fn sync_once(
        &self,
        canonical_path: Option<String>,
        initial_session: Option<Value>,
        peers: Value,
        options: Option<Value>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let engine = self.read_engine()?;
            let init_session: Option<AgentSession> =
                match opt_json_input_to_str(initial_session.as_ref(), "initialSession")? {
                    Some(raw) => Some(engine.parse_session(&raw)?),
                    None => None,
                };
            let peer_dtos: Vec<PeerTargetInput> = parse_from_input(&peers, "peers")?;
            let mut peer_targets = Vec::with_capacity(peer_dtos.len());
            for p in peer_dtos {
                peer_targets.push(PeerTarget::new(HarnessName::parse(p.harness)?, p.path));
            }
            let opts = build_sync_options(options.as_ref())?;
            let cancel = CancellationToken::new();
            let report = engine.sync_once(
                canonical_path.as_deref().map(Path::new),
                init_session.as_ref(),
                &peer_targets,
                &opts,
                &cancel,
            )?;
            to_json_value(&report, "SyncReport")
        })
    }

    /// Executes a deadline-bounded delta sync pass triggered by a lifecycle hook dispatcher.
    #[napi]
    pub fn sync_hook_event(
        &self,
        canonical_path: Option<String>,
        initial_session: Option<Value>,
        peers: Value,
        trigger: Value,
    ) -> napi::Result<Value> {
        guarded(|| {
            let engine = self.read_engine()?;
            let init_session: Option<AgentSession> =
                match opt_json_input_to_str(initial_session.as_ref(), "initialSession")? {
                    Some(raw) => Some(engine.parse_session(&raw)?),
                    None => None,
                };
            let peer_dtos: Vec<PeerTargetInput> = parse_from_input(&peers, "peers")?;
            let mut peer_targets = Vec::with_capacity(peer_dtos.len());
            for p in peer_dtos {
                peer_targets.push(PeerTarget::new(HarnessName::parse(p.harness)?, p.path));
            }
            let trig_dto: HookSyncTriggerInput = parse_from_input(&trigger, "trigger")?;
            let mut trig = HookSyncTrigger::new(
                trig_dto.hook_event,
                HarnessName::parse(trig_dto.source_harness)?,
            );
            trig.source_path = trig_dto.source_path;
            if let Some(ms) = trig_dto.deadline_ms {
                trig.deadline = Duration::from_millis(ms);
            }
            let cancel = CancellationToken::new();
            let report = engine.sync_hook_event(
                canonical_path.as_deref().map(Path::new),
                init_session.as_ref(),
                &peer_targets,
                &trig,
                &cancel,
            )?;
            to_json_value(&report, "SyncReport")
        })
    }

    /// Runs a bounded cooperative watch loop returning emitted `SyncEvent[]` without pinning the
    /// Node/Bun event loop or registering signal handlers.
    #[napi]
    pub fn watch_sessions(
        &self,
        canonical_path: Option<String>,
        peers: Value,
        options: Option<Value>,
        poll_interval_ms: Option<u32>,
        max_cycles: Option<u32>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let engine = self.read_engine()?;
            let peer_dtos: Vec<PeerTargetInput> = parse_from_input(&peers, "peers")?;
            let mut peer_targets = Vec::with_capacity(peer_dtos.len());
            for p in peer_dtos {
                peer_targets.push(PeerTarget::new(HarnessName::parse(p.harness)?, p.path));
            }
            let opts = build_sync_options(options.as_ref())?;
            let cancel = CancellationToken::new();
            let mut events: Vec<SyncEvent> = Vec::new();
            let interval = Duration::from_millis(u64::from(poll_interval_ms.unwrap_or(50)));
            let cycles_limit = usize::try_from(max_cycles.unwrap_or(1)).unwrap_or(1);
            let cycles = engine.watch_sessions(
                canonical_path.as_deref().map(Path::new),
                &peer_targets,
                &opts,
                interval,
                Some(cycles_limit),
                &cancel,
                |ev| events.push(ev),
            )?;
            Ok(json!({
                "cycles": cycles,
                "events": events,
            }))
        })
    }

    /// Captures and finalizes a checksum-verified snapshot backup bundle covering `targets`.
    #[napi]
    pub fn create_backup(
        &self,
        session_id: String,
        targets: Value,
        watermark_seq: Option<i64>,
        manual: Option<bool>,
    ) -> napi::Result<Value> {
        guarded(|| {
            let target_dtos: Vec<BackupTargetSpecInput> = parse_from_input(&targets, "targets")?;
            let target_specs: Vec<BackupTargetSpec> = target_dtos
                .into_iter()
                .map(|t| BackupTargetSpec {
                    harness: t.harness,
                    original_path: t.original_path,
                })
                .collect();
            let wm = match watermark_seq {
                Some(v) => {
                    let parsed = u64::try_from(v).map_err(|_| {
                        Error::validation(
                            "INVALID_WATERMARK_SEQ",
                            format!("watermark_seq must be non-negative (got {v})"),
                        )
                    })?;
                    Some(parsed)
                }
                None => None,
            };
            let engine = self.read_engine()?;
            let rec = engine.create_backup(session_id, wm, target_specs, manual.unwrap_or(true))?;
            to_json_value(&rec, "BackupRecord")
        })
    }

    /// Verifies snapshot archive integrity for `backupId` without modifying files on disk.
    #[napi]
    pub fn verify_backup(&self, backup_id: String) -> napi::Result<Value> {
        guarded(|| {
            let engine = self.read_engine()?;
            let ver = engine.verify_backup(&backup_id)?;
            to_json_value(&ver, "BackupVerification")
        })
    }

    /// Restores checksum-verified snapshot bytes for `backupId` back into place.
    #[napi]
    pub fn rollback_backup(&self, backup_id: String, force: Option<bool>) -> napi::Result<Value> {
        guarded(|| {
            let engine = self.read_engine()?;
            let rec = engine.rollback_backup(&backup_id, force.unwrap_or(false))?;
            to_json_value(&rec, "BackupRecord")
        })
    }

    /// Lists recorded backup journals, optionally filtered by canonical `sessionId`.
    #[napi]
    pub fn list_backups(&self, session_id: Option<String>) -> napi::Result<Value> {
        guarded(|| {
            let engine = self.read_engine()?;
            let list = engine.list_backups(session_id.as_deref())?;
            to_json_value(&list, "BackupRecord[]")
        })
    }

    /// Prunes eligible finalized automatic backups per `BackupRetentionPolicy`.
    #[napi]
    pub fn prune_backups(&self) -> napi::Result<Vec<String>> {
        guarded(|| {
            let engine = self.read_engine()?;
            engine.prune_backups()
        })
    }
}

/// Bounded streaming JSONL reader decoding incremental chunks into validated `StreamFrame`s while
/// reporting soft `incomplete_tail` watermarks.
#[napi]
pub struct NativeStreamFrameReader {
    inner: StreamFrameReader,
}

#[napi]
impl NativeStreamFrameReader {
    /// Creates a new [`NativeStreamFrameReader`] honoring optional `ResourceLimits`.
    #[napi(constructor)]
    pub fn new(limits: Option<Value>) -> napi::Result<Self> {
        guarded(|| {
            let parsed_limits = match opt_json_input_to_str(limits.as_ref(), "limits")? {
                Some(raw) => serde_json::from_str::<ResourceLimits>(&raw).map_err(|err| {
                    Error::validation(
                        "INVALID_RESOURCE_LIMITS",
                        format!("invalid ResourceLimits: {err}"),
                    )
                })?,
                None => ResourceLimits::default(),
            };
            Ok(Self {
                inner: StreamFrameReader::new(parsed_limits),
            })
        })
    }

    /// Feeds the next UTF-8 JSONL chunk and returns decoded frames plus any partial EOF tail.
    #[napi]
    pub fn push_chunk(&mut self, chunk: String) -> napi::Result<Value> {
        guarded(|| {
            let batch = self.inner.push_chunk(chunk.as_bytes())?;
            let tail = batch.incomplete_tail.map(incomplete_tail_to_value);
            Ok(json!({
                "frames": batch.frames,
                "incomplete_tail": tail,
            }))
        })
    }

    /// Returns incomplete trailing line state when waiting on more bytes, or `null` when flushed.
    #[napi]
    pub fn incomplete_tail(&self) -> napi::Result<Value> {
        guarded(|| {
            Ok(match self.inner.incomplete_tail() {
                Some(tail) => incomplete_tail_to_value(tail),
                None => Value::Null,
            })
        })
    }
}

fn incomplete_tail_to_value(tail: IncompleteTail) -> Value {
    json!({
        "offset": tail.offset,
        "buffered_bytes": tail.buffered_bytes,
    })
}

/// Discovers live sessions using ephemeral default/configured engine options.
#[napi]
pub fn discover_sessions(
    harness_filter: Option<String>,
    engine_options: Option<Value>,
) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.discover_sessions(harness_filter)
}

/// Audits environment health, identity isolation, dirty journals, and backups.
#[napi]
pub fn diagnose_environment(engine_options: Option<Value>) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.diagnose_environment()
}

/// Executes a one-shot delta sync across peers using ephemeral engine options.
#[napi]
pub fn sync_once(
    canonical_path: Option<String>,
    initial_session: Option<Value>,
    peers: Value,
    options: Option<Value>,
    engine_options: Option<Value>,
) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.sync_once(canonical_path, initial_session, peers, options)
}

/// Executes a latency-bounded hook delta sync pass using ephemeral engine options.
#[napi]
pub fn sync_hook_event(
    canonical_path: Option<String>,
    initial_session: Option<Value>,
    peers: Value,
    trigger: Value,
    engine_options: Option<Value>,
) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.sync_hook_event(
        canonical_path,
        initial_session,
        peers,
        trigger,
    )
}

/// Runs bounded cooperative watch polling using ephemeral engine options.
#[napi]
pub fn watch_sessions(
    canonical_path: Option<String>,
    peers: Value,
    options: Option<Value>,
    poll_interval_ms: Option<u32>,
    max_cycles: Option<u32>,
    engine_options: Option<Value>,
) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.watch_sessions(
        canonical_path,
        peers,
        options,
        poll_interval_ms,
        max_cycles,
    )
}

/// Creates a checksum-verified snapshot backup bundle using ephemeral engine options.
#[napi]
pub fn create_backup(
    session_id: String,
    targets: Value,
    watermark_seq: Option<i64>,
    manual: Option<bool>,
    engine_options: Option<Value>,
) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.create_backup(session_id, targets, watermark_seq, manual)
}

/// Verifies integrity of backup `backupId` using ephemeral engine options.
#[napi]
pub fn verify_backup(backup_id: String, engine_options: Option<Value>) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.verify_backup(backup_id)
}

/// Restores backup `backupId` back into place using ephemeral engine options.
#[napi]
pub fn rollback_backup(
    backup_id: String,
    force: Option<bool>,
    engine_options: Option<Value>,
) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.rollback_backup(backup_id, force)
}

/// Lists recorded backup journals using ephemeral engine options.
#[napi]
pub fn list_backups(
    session_id: Option<String>,
    engine_options: Option<Value>,
) -> napi::Result<Value> {
    NativeEngine::new(engine_options)?.list_backups(session_id)
}
