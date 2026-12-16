//! Tier-2 Profile B native host engine exposing filesystem/DB adapters, multi-identity discovery,
//! single-mode bidirectional delta sync, dirty-journal backup/rollback, environment diagnostics, and
//! optional embeddable read-only MCP routing.

use crate::portable::{
    ConvertOptions, ConvertOutput, PortableEngine, PortableEngineBuilder, SerializeFormat,
    StreamFrameReader,
};
use agent_session_adapters::{
    AdapterContext, AdapterRegistry, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter,
    DiscoveredSession,
};
use agent_session_codecs::CodecDecodeOutput;
use agent_session_core::{
    ActiveBranchView, ConflictPolicy, HandoffBundle, HandoffOptions, IncompleteTail, LowerOptions,
    PeerSnapshot, ProjectionLedger, RedactOptions, RedactionPatternBundle, RedactionRule,
    RedactionSummary, Redactor, SessionDiff, SyncPlan, TranscriptQueryResult,
};
use agent_session_mapper::{CodecHook, DeclarativeMapper, enforce_required_extensions};
#[cfg(feature = "mcp-embed")]
use agent_session_mcp::{McpRouter, McpServerConfig};
use agent_session_schema::{
    AgentSession, BuiltinHarness, Error, ExecutionStream, ExtensionRegistry,
    HarnessExtensionManifest, HarnessName, PermissionEventEntry, ResourceLimits,
    SchemaValidateOptions, SessionEntry, StreamFrame,
};
use agent_session_store::{
    BackupRecord, BackupRequest, BackupRetentionPolicy, BackupTargetSpec, BackupVerification,
    ClockPort, ENV_AGENT_SHIM_HOME, ENV_AGENT_SHIM_IDENTITY_ID, ENV_CLAUDE_CONFIG_DIR, EnvSnapshot,
    IdentityPort, IdentityProfile, LockBackupPort, OsIdentityPort, OsLockBackupPort, OsStoragePort,
    StoragePort, SystemClockPort,
};
#[cfg(feature = "watch")]
use agent_session_sync::SyncEvent;
use agent_session_sync::{
    CancellationToken, HookSyncTrigger, PeerTarget, SyncOptions, SyncOrchestrator, SyncReport,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(feature = "watch")]
use std::time::Duration;

/// Overall environment health status returned by [`Engine::diagnose_environment`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum HealthStatus {
    /// Identity roots are isolated in place, zero dirty journals exist, and configuration is valid.
    Healthy,
    /// Non-fatal warnings (such as legacy path notices or empty harness roots) were detected.
    Degraded,
    /// Critical blocking issues (such as an unfinalized dirty rollback journal) require recovery.
    Unhealthy,
}

/// Per-harness discovery health audit row returned inside [`HealthReport`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarnessHealth {
    /// Target harness slug (`codex`, `claude-code`, etc., or registered `CustomAdapter` name).
    pub harness: HarnessName,
    /// Configured storage directories audited for this harness.
    pub search_roots: Vec<PathBuf>,
    /// Number of live native sessions discovered under `search_roots`.
    pub discovered_count: usize,
}

/// Structured environment health diagnostic snapshot powering `agent-session doctor`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthReport {
    /// Aggregate health classification (`Healthy`, `Degraded`, `Unhealthy`).
    pub status: HealthStatus,
    /// Resolved state root housing backup journals and sync ledgers.
    pub state_root: PathBuf,
    /// Active `ExaDev/agent-shim` identity resolved from environment/directories if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_identity: Option<IdentityProfile>,
    /// All isolated identity profiles discovered in place (`~/.agent-shim/identities/*` or `~/.claude-use`).
    pub identities: Vec<IdentityProfile>,
    /// True when every identity's `CLAUDE_CONFIG_DIR` remains strictly in place without relocation.
    pub claude_config_dir_immutable: bool,
    /// True when zero unfinalized `snapshotted` rollback journals remain on disk/store.
    pub dirty_journals_clean: bool,
    /// Diagnostic error string if [`LockBackupPort::check_dirty_journals`] refused readiness.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dirty_journal_error: Option<String>,
    /// Total backup journal bundles currently stored.
    pub backup_count: usize,
    /// Cumulative pre-mutation byte size across stored backup journals.
    pub total_backup_bytes: u64,
    /// Per-harness root & discovery counts.
    pub harnesses: Vec<HarnessHealth>,
    /// Non-fatal diagnostic observations or setup recommendations.
    pub warnings: Vec<String>,
}

/// Structured outcome produced by [`Engine::convert_native_path`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NativeConvertOutcome {
    /// Originating harness read from disk/store.
    pub source_harness: HarnessName,
    /// Requested destination harness (built-in, `x-*` extension, or `canonical` IR).
    pub target_harness: HarnessName,
    /// Lowered/redacted canonical IR document produced by conversion.
    pub canonical_session: AgentSession,
    /// Native adapter write outcome when `target_path` targeted a native harness store.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub write_outcome: Option<AdapterWriteOutcome>,
    /// Serialized canonical JSON when writing or targeting `canonical` IR directly.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_json: Option<String>,
    /// Redaction summary when privacy redaction ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redaction_summary: Option<RedactionSummary>,
    /// Trailing partial EOF watermark detected while reading source JSONL logs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_tail: Option<IncompleteTail>,
    /// True when executed without mutating files/databases.
    pub dry_run: bool,
}

/// Fluent builder constructing a Profile B native host [`Engine`] with injectable I/O, locking,
/// clock, and identity ports cleanly separated for simulation and host embedding.
pub struct EngineBuilder {
    state_root: Option<PathBuf>,
    limits: ResourceLimits,
    retention_policy: BackupRetentionPolicy,
    storage: Option<Arc<dyn StoragePort>>,
    lock_backup: Option<Arc<dyn LockBackupPort>>,
    identity: Option<Arc<dyn IdentityPort>>,
    clock: Option<Arc<dyn ClockPort>>,
    search_roots: Option<BTreeMap<HarnessName, Vec<PathBuf>>>,
    env_snapshot: Option<EnvSnapshot>,
    portable: PortableEngineBuilder,
    adapters: AdapterRegistry,
    extra_redaction_rules: Vec<RedactionRule>,
    extra_redaction_bundles: Vec<RedactionPatternBundle>,
}

impl Default for EngineBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for EngineBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineBuilder")
            .field("state_root", &self.state_root)
            .field("limits", &self.limits)
            .field("retention_policy", &self.retention_policy)
            .field("adapters", &self.adapters)
            .finish_non_exhaustive()
    }
}

impl EngineBuilder {
    /// Creates a new [`EngineBuilder`] initialized with built-in adapters, schemas, and default limits.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state_root: None,
            limits: ResourceLimits::default(),
            retention_policy: BackupRetentionPolicy::default(),
            storage: None,
            lock_backup: None,
            identity: None,
            clock: None,
            search_roots: None,
            env_snapshot: None,
            portable: PortableEngineBuilder::new(),
            adapters: AdapterRegistry::with_builtins(),
            extra_redaction_rules: Vec::new(),
            extra_redaction_bundles: Vec::new(),
        }
    }

    /// Sets `<state_root>` where sync ledgers, advisory locks, and rollback journals reside.
    #[must_use]
    pub fn state_root(mut self, root: impl Into<PathBuf>) -> Self {
        self.state_root = Some(root.into());
        self
    }

    /// Overrides resource bounds across decoding, streaming, decompression, and MCP validation.
    #[must_use]
    pub fn with_limits(mut self, limits: ResourceLimits) -> Self {
        self.limits = limits.clone();
        self.portable = self.portable.with_limits(limits);
        self
    }

    /// Overrides bounded automatic backup retention policy.
    #[must_use]
    pub const fn with_retention_policy(mut self, policy: BackupRetentionPolicy) -> Self {
        self.retention_policy = policy;
        self
    }

    /// Injects a custom [`StoragePort`] (for deterministic in-memory testing or sandboxed VFS).
    #[must_use]
    pub fn with_storage_port(mut self, storage: Arc<dyn StoragePort>) -> Self {
        self.storage = Some(storage);
        self
    }

    /// Injects a custom [`LockBackupPort`] coordinating advisory locks, dirty-journal checks, and backups.
    #[must_use]
    pub fn with_lock_backup_port(mut self, lock_backup: Arc<dyn LockBackupPort>) -> Self {
        self.lock_backup = Some(lock_backup);
        self
    }

    /// Injects a custom [`IdentityPort`] overriding OS `agent-shim` discovery.
    #[must_use]
    pub fn with_identity_port(mut self, identity: Arc<dyn IdentityPort>) -> Self {
        self.identity = Some(identity);
        self
    }

    /// Injects a custom [`ClockPort`] for deterministic timestamps in tests/simulation.
    #[must_use]
    pub fn with_clock_port(mut self, clock: Arc<dyn ClockPort>) -> Self {
        self.clock = Some(clock);
        self
    }

    /// Overrides per-harness session discovery root paths.
    #[must_use]
    pub fn with_search_roots(mut self, roots: BTreeMap<HarnessName, Vec<PathBuf>>) -> Self {
        self.search_roots = Some(roots);
        self
    }

    /// Supplies an explicit [`EnvSnapshot`] used to derive OS identity & default search roots without
    /// mutating process environment state.
    #[must_use]
    pub fn with_env_snapshot(mut self, env: EnvSnapshot) -> Self {
        self.env_snapshot = Some(env);
        self
    }

    /// Registers a custom [`CustomAdapter`] plugin enabling native OS discovery/read/write for an
    /// external `x-*` or reverse-DNS harness.
    #[must_use]
    pub fn register_custom_adapter(mut self, adapter: Arc<dyn CustomAdapter>) -> Self {
        self.adapters.register_custom(adapter);
        self
    }

    /// Stages an offline JSON Schema string with optional SHA-256 verification.
    pub fn stage_schema_str(
        mut self,
        uri: impl Into<String>,
        raw_json: &str,
        expected_sha256: Option<&str>,
    ) -> Result<Self, Error> {
        self.portable = self
            .portable
            .stage_schema_str(uri, raw_json, expected_sha256)?;
        Ok(self)
    }

    /// Pins a trusted SHA-256 digest for schema URI `uri`.
    #[must_use]
    pub fn pin_schema_sha256(mut self, uri: impl Into<String>, sha256: impl Into<String>) -> Self {
        self.portable = self.portable.pin_schema_sha256(uri, sha256);
        self
    }

    /// Pins a trusted SHA-256 digest for manifest key `key`.
    #[must_use]
    pub fn pin_manifest_sha256(
        mut self,
        key: impl Into<String>,
        sha256: impl Into<String>,
    ) -> Self {
        self.portable = self.portable.pin_manifest_sha256(key, sha256);
        self
    }

    /// Registers a validated [`HarnessExtensionManifest`] offline.
    pub fn register_manifest(
        mut self,
        alias_uri: Option<&str>,
        manifest: HarnessExtensionManifest,
    ) -> Result<Self, Error> {
        self.portable = self.portable.register_manifest(alias_uri, manifest)?;
        Ok(self)
    }

    /// Stages a `crossmap` declarative crosswalk spec for extension mappings.
    pub fn register_declarative_mapper(
        mut self,
        spec_uri: impl Into<String>,
        crosswalk_spec: Value,
    ) -> Result<Self, Error> {
        self.portable = self
            .portable
            .register_declarative_mapper(spec_uri, crosswalk_spec)?;
        Ok(self)
    }

    /// Registers a bidirectional [`CodecHook`] invoked by `"codec"` crosswalk rules.
    #[must_use]
    pub fn register_custom_codec(mut self, hook: impl CodecHook) -> Self {
        self.portable = self.portable.register_custom_codec(hook);
        self
    }

    /// Appends a compiled custom [`RedactionRule`] to the engine sanitizer.
    pub fn register_redaction_rule(mut self, rule: &RedactionRule) -> Result<Self, Error> {
        self.portable = self.portable.register_redaction_rule(rule)?;
        self.extra_redaction_rules.push(rule.clone());
        Ok(self)
    }

    /// Appends a [`RedactionPatternBundle`] (such as `x-agent-comms` invite patterns) to the engine.
    pub fn register_redaction_bundle(
        mut self,
        bundle: &RedactionPatternBundle,
    ) -> Result<Self, Error> {
        self.portable = self.portable.register_redaction_bundle(bundle)?;
        self.extra_redaction_bundles.push(bundle.clone());
        Ok(self)
    }

    /// Builds the configured Profile B native [`Engine`].
    #[must_use]
    pub fn build(self) -> Engine {
        let portable = self.portable.build();
        let env = self.env_snapshot.unwrap_or_else(EnvSnapshot::capture_os);
        let state_root = self
            .state_root
            .unwrap_or_else(|| derive_default_state_root(&env));

        let clock: Arc<dyn ClockPort> = self.clock.unwrap_or_else(|| Arc::new(SystemClockPort));
        let storage: Arc<dyn StoragePort> = self.storage.unwrap_or_else(|| Arc::new(OsStoragePort));
        let lock_backup: Arc<dyn LockBackupPort> = self
            .lock_backup
            .unwrap_or_else(|| Arc::new(OsLockBackupPort::new(&state_root, Arc::clone(&clock))));
        let identity: Arc<dyn IdentityPort> = self
            .identity
            .unwrap_or_else(|| Arc::new(OsIdentityPort::from_env_snapshot(env.clone())));

        let mut context = AdapterContext::with_ports(storage, lock_backup, identity, clock);
        context.limits = self.limits;
        context.retention_policy = self.retention_policy;
        context.registry = portable.extensions().clone();

        let search_roots = self
            .search_roots
            .unwrap_or_else(|| derive_default_search_roots(&env));

        Engine {
            portable,
            context,
            adapters: self.adapters,
            state_root,
            search_roots,
            extra_redaction_rules: self.extra_redaction_rules,
            extra_redaction_bundles: self.extra_redaction_bundles,
        }
    }
}

/// Profile B native host engine providing direct access to OS harness discovery, file/DB/zstd
/// adapters, bidirectional delta synchronization, crash-safe backup/rollback journals, environment
/// diagnostics, and embeddable read-only MCP routing, alongside every Profile A method.
pub struct Engine {
    portable: PortableEngine,
    context: AdapterContext,
    adapters: AdapterRegistry,
    state_root: PathBuf,
    search_roots: BTreeMap<HarnessName, Vec<PathBuf>>,
    extra_redaction_rules: Vec<RedactionRule>,
    extra_redaction_bundles: Vec<RedactionPatternBundle>,
}

impl fmt::Debug for Engine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Engine")
            .field("state_root", &self.state_root)
            .field("adapters", &self.adapters)
            .field("search_roots", &self.search_roots)
            .field("portable", &self.portable)
            .finish_non_exhaustive()
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

impl Engine {
    /// Returns an [`EngineBuilder`] for injecting custom ports, roots, manifests, or redaction rules.
    #[must_use]
    pub fn builder() -> EngineBuilder {
        EngineBuilder::new()
    }

    /// Constructs a live OS-backed [`Engine`] using standard environment defaults.
    #[must_use]
    pub fn new() -> Self {
        EngineBuilder::new().build()
    }

    /// Returns a shared reference to the underlying [`PortableEngine`].
    #[must_use]
    pub const fn portable(&self) -> &PortableEngine {
        &self.portable
    }

    /// Returns a mutable reference to the underlying [`PortableEngine`] while keeping context synced.
    pub fn portable_mut(&mut self) -> &mut PortableEngine {
        &mut self.portable
    }

    /// Returns a shared reference to the active [`AdapterContext`].
    #[must_use]
    pub const fn context(&self) -> &AdapterContext {
        &self.context
    }

    /// Returns a shared reference to the [`AdapterRegistry`].
    #[must_use]
    pub const fn adapters(&self) -> &AdapterRegistry {
        &self.adapters
    }

    /// Returns `<state_root>` where sync ledgers, locks, and backup bundles are persisted.
    #[must_use]
    pub fn state_root(&self) -> &Path {
        &self.state_root
    }

    /// Returns configured per-harness native session search roots.
    #[must_use]
    pub const fn search_roots(&self) -> &BTreeMap<HarnessName, Vec<PathBuf>> {
        &self.search_roots
    }

    /// Registers a [`CustomAdapter`] plugin directly into the host adapter registry.
    pub fn register_custom_adapter(&mut self, adapter: Arc<dyn CustomAdapter>) {
        self.adapters.register_custom(adapter);
    }

    /// Registers a validated [`HarnessExtensionManifest`] and keeps [`AdapterContext::registry`] in sync.
    pub fn register_manifest(
        &mut self,
        alias_uri: Option<&str>,
        manifest: HarnessExtensionManifest,
    ) -> Result<(), Error> {
        self.portable.register_manifest(alias_uri, manifest)?;
        self.context.registry = self.portable.extensions().clone();
        Ok(())
    }

    /// Stages a `crossmap` declarative crosswalk spec for extension mappings.
    pub fn register_declarative_mapper(
        &mut self,
        spec_uri: impl Into<String>,
        crosswalk_spec: Value,
    ) -> Result<(), Error> {
        self.portable
            .register_declarative_mapper(spec_uri, crosswalk_spec)
    }

    /// Registers a host-supplied [`CodecHook`] for `"codec"` crosswalk rules.
    pub fn register_custom_codec(&mut self, hook: impl CodecHook) {
        self.portable.register_custom_codec(hook);
    }

    /// Appends a compiled custom [`RedactionRule`] to the engine sanitizer.
    pub fn register_redaction_rule(&mut self, rule: &RedactionRule) -> Result<(), Error> {
        self.portable.register_redaction_rule(rule)?;
        self.extra_redaction_rules.push(rule.clone());
        Ok(())
    }

    /// Appends all rules inside `bundle` to the engine sanitizer.
    pub fn register_redaction_bundle(
        &mut self,
        bundle: &RedactionPatternBundle,
    ) -> Result<(), Error> {
        self.portable.register_redaction_bundle(bundle)?;
        self.extra_redaction_bundles.push(bundle.clone());
        Ok(())
    }

    /// Returns the active [`DeclarativeMapper`].
    #[must_use]
    pub const fn mapper(&self) -> &DeclarativeMapper {
        self.portable.mapper()
    }

    /// Returns the active [`Redactor`].
    #[must_use]
    pub const fn redactor(&self) -> &Redactor {
        self.portable.redactor()
    }

    /// Returns the offline [`ExtensionRegistry`].
    #[must_use]
    pub const fn extensions(&self) -> &ExtensionRegistry {
        self.portable.extensions()
    }

    // ── Profile A Delegations ───────────────────────────────────────────────

    /// Parses and bounds-checks a JSON string into a canonical [`AgentSession`].
    pub fn parse_session(&self, json_str: &str) -> Result<AgentSession, Error> {
        self.portable.parse_session(json_str)
    }

    /// Parses and bounds-checks a single JSONL stream line into a [`StreamFrame`].
    pub fn parse_stream_frame(&self, line: &str) -> Result<StreamFrame, Error> {
        self.portable.parse_stream_frame(line)
    }

    /// Creates a bounded [`StreamFrameReader`] honoring configured resource limits.
    #[must_use]
    pub fn stream_reader(&self) -> StreamFrameReader {
        self.portable.stream_reader()
    }

    /// Serializes an [`AgentSession`] as compact, pretty, or canonical RFC 8785 JSON.
    pub fn serialize_session(
        &self,
        session: &AgentSession,
        format: SerializeFormat,
    ) -> Result<String, Error> {
        self.portable.serialize_session(session, format)
    }

    /// Validates a typed [`AgentSession`] against Pass 1 core and Pass 2 offline manifest schemas.
    pub fn validate_session(
        &self,
        session: &AgentSession,
        options: &SchemaValidateOptions,
    ) -> Result<(), Error> {
        self.portable.validate_session(session, options)
    }

    /// Validates a parsed [`Value`] against Pass 1 core and Pass 2 offline manifest schemas.
    pub fn validate_session_value(
        &self,
        doc: &Value,
        options: &SchemaValidateOptions,
    ) -> Result<(), Error> {
        self.portable.validate_session_value(doc, options)
    }

    /// Validates a parsed `HarnessExtensionManifest` JSON [`Value`] offline.
    pub fn validate_manifest(
        &self,
        manifest_val: &Value,
    ) -> Result<HarnessExtensionManifest, Error> {
        self.portable.validate_manifest(manifest_val)
    }

    /// Composes a fresh offline [`ExtensionRegistry`] from raw JSON schemas and manifests.
    pub fn compose_extension_registry(
        &self,
        schemas: &[(&str, &str, Option<&str>)],
        manifests: &[(&str, &str, Option<&str>)],
    ) -> Result<ExtensionRegistry, Error> {
        self.portable.compose_extension_registry(schemas, manifests)
    }

    /// Decodes an in-memory built-in native bundle via Profile A codecs.
    pub fn decode_native(
        &self,
        payload: &agent_session_codecs::NativeSessionPayload,
    ) -> Result<CodecDecodeOutput, Error> {
        self.portable.decode_native(payload)
    }

    /// Encodes a canonical [`AgentSession`] into an in-memory native bundle via Profile A codecs.
    pub fn encode_native(
        &self,
        session: &AgentSession,
        target: BuiltinHarness,
        options: &LowerOptions,
    ) -> Result<
        agent_session_codecs::CodecEncodeOutput<agent_session_codecs::NativeSessionPayload>,
        Error,
    > {
        self.portable.encode_native(session, target, options)
    }

    /// Converts/lowers an in-memory [`AgentSession`] cleanly per `options`.
    pub fn convert_session(
        &self,
        session: &AgentSession,
        options: &ConvertOptions,
    ) -> Result<ConvertOutput, Error> {
        self.portable.convert_session(session, options)
    }

    /// Computes a pure in-memory [`SyncPlan`] across peer snapshots and projection ledger state.
    pub fn plan_delta_sync(
        &self,
        canonical: &AgentSession,
        peers: &[PeerSnapshot],
        ledger: &ProjectionLedger,
        conflict_policy: ConflictPolicy,
    ) -> Result<SyncPlan, Error> {
        self.portable
            .plan_delta_sync(canonical, peers, ledger, conflict_policy)
    }

    /// Resolves root-to-leaf canonical entries along the specified or active stream.
    pub fn traverse_active_branch(
        &self,
        session: &AgentSession,
        stream_id: Option<&str>,
        apply_context_edits: bool,
        follow_logical_parents: bool,
    ) -> Result<ActiveBranchView, Error> {
        self.portable.traverse_active_branch(
            session,
            stream_id,
            apply_context_edits,
            follow_logical_parents,
        )
    }

    /// Lists declared [`ExecutionStream`]s in canonical order.
    #[must_use]
    pub fn list_streams(&self, session: &AgentSession) -> Vec<ExecutionStream> {
        self.portable.list_streams(session)
    }

    /// Extracts latest user turn, per-turn tools, and outcomes across harnesses.
    pub fn query_transcript(
        &self,
        session: &AgentSession,
        stream_id: Option<&str>,
    ) -> Result<TranscriptQueryResult, Error> {
        self.portable.query_transcript(session, stream_id)
    }

    /// Extracts all canonical [`PermissionEventEntry`] audit records in sequence order.
    #[must_use]
    pub fn extract_permission_events(&self, session: &AgentSession) -> Vec<PermissionEventEntry> {
        self.portable.extract_permission_events(session)
    }

    /// Filters canonical entries using an `ExaDev/trilean` predicate JSON expression.
    pub fn filter_entries(
        &self,
        entries: &[SessionEntry],
        trilean_predicate: &Value,
    ) -> Result<Vec<SessionEntry>, Error> {
        self.portable.filter_entries(entries, trilean_predicate)
    }

    /// Computes a deterministic structural diff across two canonical [`AgentSession`] documents.
    #[must_use]
    pub fn diff_sessions(&self, left: &AgentSession, right: &AgentSession) -> SessionDiff {
        self.portable.diff_sessions(left, right)
    }

    /// Builds a target-budgeted structured [`HandoffBundle`].
    pub fn build_handoff(
        &self,
        session: &AgentSession,
        options: &HandoffOptions,
    ) -> Result<HandoffBundle, Error> {
        self.portable.build_handoff(session, options)
    }

    /// Sanitizes secrets, home paths, and optional cryptographic/raw carriers cleanly.
    pub fn redact_session(
        &self,
        session: &AgentSession,
        options: &RedactOptions,
    ) -> Result<(AgentSession, RedactionSummary), Error> {
        self.portable.redact_session(session, options)
    }

    // ── Profile B Native Storage, Discovery, Sync, Backup & MCP ─────────────

    /// Reads and decodes a live native harness session file or SQLite store at `path`.
    pub fn read_native_path(
        &self,
        harness: &HarnessName,
        path: &Path,
    ) -> Result<CodecDecodeOutput, Error> {
        self.adapters.read(harness, path, &self.context)
    }

    /// Encodes and transactionally writes `session` into native storage at `target`.
    pub fn write_native_path(
        &self,
        harness: &HarnessName,
        session: &AgentSession,
        target: &Path,
        options: &AdapterWriteOptions,
    ) -> Result<AdapterWriteOutcome, Error> {
        self.adapters
            .write(harness, session, target, options, &self.context)
    }

    /// Reads native session at `source_path` (`source_harness`), enforces `required: true` extensions,
    /// applies optional privacy redaction, lowers/converts via `options`, and optionally writes
    /// atomically to `target_path` unless `options.dry_run == true`.
    pub fn convert_native_path(
        &self,
        source_harness: &HarnessName,
        source_path: &Path,
        target_path: Option<&Path>,
        options: &ConvertOptions,
    ) -> Result<NativeConvertOutcome, Error> {
        let decoded = self
            .adapters
            .read(source_harness, source_path, &self.context)?;
        let _optional = enforce_required_extensions(
            &decoded.session,
            self.portable.mapper(),
            Some(self.portable.extensions()),
            options.allow_unknown_required_extensions,
        )?;

        let (working_session, redaction_summary) = match &options.redact_options {
            Some(redact_opts) => {
                let (sanitized, summary) = self
                    .portable
                    .redact_session(&decoded.session, redact_opts)?;
                (sanitized, Some(summary))
            }
            None => (decoded.session, None),
        };

        let mut lower_opts = LowerOptions::new(options.target_harness.clone());
        lower_opts.tunnel_policy = options.tunnel_policy;
        lower_opts.strict_lossless = options.strict_lossless;
        lower_opts.allow_unknown_required_extensions = options.allow_unknown_required_extensions;
        lower_opts.dry_run = options.dry_run;

        let is_canonical_target = options.target_harness.as_str() == "canonical";

        if is_canonical_target {
            let json = self
                .portable
                .serialize_session(&working_session, SerializeFormat::Pretty)?;
            if let Some(dest) = target_path
                && !options.dry_run
            {
                let _lock = self.context.lock_backup.acquire_lock(
                    &working_session.session.id,
                    dest,
                    std::time::Duration::from_millis(250),
                )?;
                let targets = vec![dest.to_path_buf()];
                self.context.lock_backup.check_dirty_journals(&targets)?;
                self.context.storage.write_atomic(dest, json.as_bytes())?;
            }
            return Ok(NativeConvertOutcome {
                source_harness: source_harness.clone(),
                target_harness: options.target_harness.clone(),
                canonical_session: working_session,
                write_outcome: None,
                canonical_json: Some(json),
                redaction_summary,
                incomplete_tail: decoded.incomplete_tail,
                dry_run: options.dry_run,
            });
        }

        if let Some(dest) = target_path {
            let mut write_opts = AdapterWriteOptions::new(options.target_harness.clone());
            write_opts.lower_options = lower_opts;
            write_opts.dry_run = options.dry_run;
            let write_outcome = self.adapters.write(
                &options.target_harness,
                &working_session,
                dest,
                &write_opts,
                &self.context,
            )?;
            let lowered = self.portable.convert_session(&working_session, options)?;
            return Ok(NativeConvertOutcome {
                source_harness: source_harness.clone(),
                target_harness: options.target_harness.clone(),
                canonical_session: lowered.canonical_session,
                write_outcome: Some(write_outcome),
                canonical_json: None,
                redaction_summary,
                incomplete_tail: decoded.incomplete_tail,
                dry_run: options.dry_run,
            });
        }

        let lowered = self.portable.convert_session(&working_session, options)?;
        let json = self
            .portable
            .serialize_session(&lowered.canonical_session, SerializeFormat::Pretty)?;
        Ok(NativeConvertOutcome {
            source_harness: source_harness.clone(),
            target_harness: options.target_harness.clone(),
            canonical_session: lowered.canonical_session,
            write_outcome: None,
            canonical_json: Some(json),
            redaction_summary,
            incomplete_tail: decoded.incomplete_tail,
            dry_run: options.dry_run,
        })
    }

    /// Discovers live sessions across all configured harnesses (or only `harness_filter`).
    pub fn discover_sessions(
        &self,
        harness_filter: Option<&HarnessName>,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let mut sessions = self
            .adapters
            .discover_all(&self.search_roots, &self.context)?;
        if let Some(target) = harness_filter {
            sessions.retain(|s| &s.harness == target);
        }
        sessions.sort_by(|a, b| {
            b.updated_at_unix_secs
                .unwrap_or(0)
                .cmp(&a.updated_at_unix_secs.unwrap_or(0))
                .then_with(|| a.harness.cmp(&b.harness))
                .then_with(|| a.native_session_id.cmp(&b.native_session_id))
                .then_with(|| a.path.cmp(&b.path))
        });
        Ok(sessions)
    }

    /// Audits configured harness roots, `agent-shim` identity isolation, dirty rollback journals,
    /// and backup retention state without modifying files on disk (`agent-session doctor`).
    pub fn diagnose_environment(&self) -> Result<HealthReport, Error> {
        let mut warnings = Vec::new();

        let active_identity = match self.context.identity.resolve_active_identity() {
            Ok(id) => id,
            Err(err) => {
                warnings.push(format!("failed resolving active identity: {}", err.message));
                None
            }
        };

        let identities = match self.context.identity.list_identities() {
            Ok(list) => list,
            Err(err) => {
                warnings.push(format!("failed listing identities: {}", err.message));
                Vec::new()
            }
        };

        let mut seen_config_dirs = BTreeSet::new();
        let mut claude_config_dir_immutable = true;
        for profile in &identities {
            if !seen_config_dirs.insert(profile.claude_config_dir.clone()) {
                claude_config_dir_immutable = false;
                warnings.push(format!(
                    "duplicate CLAUDE_CONFIG_DIR '{}' across identities violates isolation",
                    profile.claude_config_dir.display()
                ));
            }
            if profile.is_legacy
                && profile
                    .claude_config_dir
                    .file_name()
                    .and_then(|s| s.to_str())
                    != Some(".claude-use")
            {
                claude_config_dir_immutable = false;
                warnings.push(format!(
                    "legacy identity '{}' relocated away from .claude-use",
                    profile.id
                ));
            }
        }

        let (dirty_journals_clean, dirty_journal_error) =
            match self.context.lock_backup.check_dirty_journals(&[]) {
                Ok(()) => (true, None),
                Err(err) => (false, Some(err.message)),
            };

        let backups = match self.context.lock_backup.list_backups(None) {
            Ok(b) => b,
            Err(err) => {
                warnings.push(format!("failed listing backup journals: {}", err.message));
                Vec::new()
            }
        };
        let backup_count = backups.len();
        let total_backup_bytes: u64 = backups.iter().map(BackupRecord::total_bytes).sum();

        let discovered = match self
            .adapters
            .discover_all(&self.search_roots, &self.context)
        {
            Ok(d) => d,
            Err(err) => {
                warnings.push(format!("discovery encountered errors: {}", err.message));
                Vec::new()
            }
        };

        let mut harnesses = Vec::new();
        for h in self.adapters.harnesses() {
            let roots = self.search_roots.get(&h).cloned().unwrap_or_default();
            let count = discovered.iter().filter(|d| d.harness == h).count();
            harnesses.push(HarnessHealth {
                harness: h,
                search_roots: roots,
                discovered_count: count,
            });
        }

        let status = if !dirty_journals_clean || !claude_config_dir_immutable {
            HealthStatus::Unhealthy
        } else if !warnings.is_empty() {
            HealthStatus::Degraded
        } else {
            HealthStatus::Healthy
        };

        Ok(HealthReport {
            status,
            state_root: self.state_root.clone(),
            active_identity,
            identities,
            claude_config_dir_immutable,
            dirty_journals_clean,
            dirty_journal_error,
            backup_count,
            total_backup_bytes,
            harnesses,
            warnings,
        })
    }

    fn sync_orchestrator(&self) -> SyncOrchestrator {
        SyncOrchestrator::new(
            Arc::new(self.adapters.clone()),
            self.context.clone(),
            &self.state_root,
        )
    }

    /// Applies an existing [`SyncPlan`] atomically across canonical state, ledger, and peers.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_sync_plan(
        &self,
        canonical: &AgentSession,
        plan: &SyncPlan,
        ledger: &mut ProjectionLedger,
        canonical_path: Option<&Path>,
        peers: &[PeerTarget],
        opts: &SyncOptions,
        cancel: &CancellationToken,
    ) -> Result<SyncReport, Error> {
        self.sync_orchestrator().apply_sync_plan(
            canonical,
            plan,
            ledger,
            canonical_path,
            peers,
            opts,
            cancel,
        )
    }

    /// Executes a single atomic, echo-free bidirectional delta synchronization sweep across `peers`.
    pub fn sync_once(
        &self,
        canonical_path: Option<&Path>,
        initial_session: Option<&AgentSession>,
        peers: &[PeerTarget],
        opts: &SyncOptions,
        cancel: &CancellationToken,
    ) -> Result<SyncReport, Error> {
        self.sync_orchestrator()
            .sync_once(canonical_path, initial_session, peers, opts, cancel)
    }

    /// Executes a deadline-bounded delta sync pass triggered by a lifecycle hook dispatcher.
    pub fn sync_hook_event(
        &self,
        canonical_path: Option<&Path>,
        initial_session: Option<&AgentSession>,
        peers: &[PeerTarget],
        trigger: &HookSyncTrigger,
        cancel: &CancellationToken,
    ) -> Result<SyncReport, Error> {
        self.sync_orchestrator().sync_hook_event(
            canonical_path,
            initial_session,
            peers,
            trigger,
            cancel,
        )
    }

    /// Cooperative polling watch loop emitting typed [`SyncEvent`] notifications until canceled or
    /// `max_cycles` finishes.
    #[cfg(feature = "watch")]
    #[allow(clippy::too_many_arguments)]
    pub fn watch_sessions(
        &self,
        canonical_path: Option<&Path>,
        peers: &[PeerTarget],
        opts: &SyncOptions,
        poll_interval: Duration,
        max_cycles: Option<usize>,
        cancel: &CancellationToken,
        on_event: impl FnMut(SyncEvent),
    ) -> Result<usize, Error> {
        self.sync_orchestrator().watch_sessions(
            canonical_path,
            peers,
            opts,
            poll_interval,
            max_cycles,
            cancel,
            on_event,
        )
    }

    /// Captures and finalizes a checksum-verified snapshot backup bundle covering `targets`.
    ///
    /// Transitions the bundle cleanly from `Snapshotted` to `Committed` so standalone checkpoints
    /// never trigger false dirty-journal blocks while remaining restorable via [`Engine::rollback_backup`].
    pub fn create_backup(
        &self,
        session_id: impl Into<String>,
        watermark_seq: Option<u64>,
        targets: Vec<BackupTargetSpec>,
        manual: bool,
    ) -> Result<BackupRecord, Error> {
        let session_id = session_id.into();
        let req = BackupRequest::new(session_id.clone(), watermark_seq, targets, manual);
        let mut record = self.context.lock_backup.create_backup(req)?;
        self.context
            .lock_backup
            .mark_committed(&record.backup_id, &BTreeMap::new())?;
        if let Some(updated) = self
            .context
            .lock_backup
            .list_backups(Some(&session_id))?
            .into_iter()
            .find(|b| b.backup_id == record.backup_id)
        {
            return Ok(updated);
        }
        record.state = agent_session_store::JournalState::Committed;
        Ok(record)
    }

    /// Verifies snapshot archive integrity for `backup_id` without modifying files on disk.
    pub fn verify_backup(&self, backup_id: &str) -> Result<BackupVerification, Error> {
        self.context.lock_backup.verify_backup(backup_id)
    }

    /// Restores checksum-verified snapshot bytes for `backup_id` back into place.
    pub fn rollback_backup(&self, backup_id: &str, force: bool) -> Result<BackupRecord, Error> {
        self.context.lock_backup.rollback_backup(backup_id, force)
    }

    /// Lists recorded backup journals, optionally filtered by canonical `session_id`.
    pub fn list_backups(&self, session_id: Option<&str>) -> Result<Vec<BackupRecord>, Error> {
        self.context.lock_backup.list_backups(session_id)
    }

    /// Prunes eligible finalized automatic backups per [`BackupRetentionPolicy`], never pruning
    /// manual backups or unfinalized `snapshotted` crash journals.
    pub fn prune_backups(&self) -> Result<Vec<String>, Error> {
        let now = self.context.clock.now_unix_secs();
        self.context
            .lock_backup
            .prune_backups(&self.context.retention_policy, now)
    }

    /// Builds an embeddable read-only [`McpRouter`] wired to this engine's search roots, ports,
    /// adapters, offline extension registry, limits, and custom redaction rules.
    #[cfg(feature = "mcp-embed")]
    #[must_use]
    pub fn mcp_router(&self, config_override: Option<McpServerConfig>) -> McpRouter {
        let mut cfg = config_override
            .unwrap_or_else(|| McpServerConfig::with_roots(self.search_roots.clone()));
        if cfg.search_roots.is_empty() && !self.search_roots.is_empty() {
            cfg.search_roots = self.search_roots.clone();
        }
        cfg.limits = self.portable.limits().clone();
        for rule in &self.extra_redaction_rules {
            if !cfg.extra_redaction_rules.contains(rule) {
                cfg.extra_redaction_rules.push(rule.clone());
            }
        }
        for bundle in &self.extra_redaction_bundles {
            if !cfg.extra_redaction_bundles.contains(bundle) {
                cfg.extra_redaction_bundles.push(bundle.clone());
            }
        }
        McpRouter::with_registries(
            cfg,
            self.context.clone(),
            self.adapters.clone(),
            self.portable.extensions().clone(),
        )
    }
}

fn derive_default_state_root(env: &EnvSnapshot) -> PathBuf {
    if let Some(home) = env.get("HOME").or_else(|| env.get("USERPROFILE")) {
        return PathBuf::from(home).join(".agent-session");
    }
    PathBuf::from(".agent-session")
}

fn derive_default_search_roots(env: &EnvSnapshot) -> BTreeMap<HarnessName, Vec<PathBuf>> {
    let mut roots: BTreeMap<HarnessName, Vec<PathBuf>> = BTreeMap::new();
    let home = env
        .get("HOME")
        .or_else(|| env.get("USERPROFILE"))
        .map(PathBuf::from);

    let mut claude_roots: Vec<PathBuf> = Vec::new();
    if let Some(cfg) = env.get(ENV_CLAUDE_CONFIG_DIR) {
        claude_roots.push(PathBuf::from(cfg));
    }
    if let Some(shim_home) = env.get(ENV_AGENT_SHIM_HOME) {
        if let Some(identity_id) = env.get(ENV_AGENT_SHIM_IDENTITY_ID) {
            claude_roots.push(
                PathBuf::from(shim_home)
                    .join("identities")
                    .join(identity_id)
                    .join("claude"),
            );
        } else {
            claude_roots.push(PathBuf::from(shim_home).join("identities"));
        }
    }
    if let Some(home_dir) = &home {
        claude_roots.push(home_dir.join(".claude"));
        claude_roots.push(home_dir.join(".claude-use"));

        roots.insert(
            HarnessName::Builtin(BuiltinHarness::Codex),
            vec![home_dir.join(".codex").join("sessions")],
        );
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::Agy),
            vec![home_dir.join(".gemini").join("antigravity")],
        );
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::Pi),
            vec![home_dir.join(".pi").join("agent").join("sessions")],
        );
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::T3Code),
            vec![home_dir.join(".t3").join("userdata")],
        );
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::Strix),
            vec![home_dir.join(".strix")],
        );
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::Kilo),
            vec![
                home_dir.join(".kilo"),
                home_dir.join(".local").join("share").join("kilo"),
            ],
        );
    }
    if !claude_roots.is_empty() {
        roots.insert(
            HarnessName::Builtin(BuiltinHarness::ClaudeCode),
            claude_roots,
        );
    }
    roots
}
