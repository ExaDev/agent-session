//! Pure-Rust testable sans-I/O implementation backing all JS/WASM entrypoints.

use agent_session_codecs::{
    CodecDecodeOutput, CodecEncodeOutput, NativeSessionPayload, convert_native as codecs_convert,
    decode_native as codecs_decode, encode_native as codecs_encode,
};
use agent_session_core::{
    ActiveBranchView, ConflictPolicy, DecodedStreamBatch, HandoffBundle, HandoffOptions,
    IncompleteTail, LowerOptions, PeerSnapshot, ProjectionLedger, ProjectionRecord, RedactOptions,
    RedactionSummary, Redactor, SessionDiff, StreamDecoder, SyncAction, SyncPlan,
    TranscriptQueryResult, TunnelPolicy, build_handoff as core_build_handoff,
    compact_stream_frames as core_compact_stream, diff_sessions as core_diff_sessions,
    entry_content_fingerprint as core_entry_fingerprint,
    extract_permission_events as core_extract_permission_events,
    filter_entries as core_filter_entries, lower_session as core_lower_session,
    materialize_stream_frames as core_materialize_stream, plan_delta_sync as core_plan_delta_sync,
    query_transcript as core_query_transcript, traverse_active_branch as core_traverse_branch,
    unpack_tunnel_envelope as core_unpack_tunnel,
};
use agent_session_mapper::{DeclarativeMapper, enforce_required_extensions};
use agent_session_schema::{
    AgentSession, BuiltinHarness, CanonicalToolName, DeclarativeMappingScope, Error, ErrorKind,
    ExecutionStream, ExtensionRegistry, FidelityReport, HarnessExtensionManifest, HarnessName,
    NativeRowId, PermissionEventEntry, ResourceLimits, SchemaValidateOptions, SessionEntry,
    StreamFrame, SyncCursor, TunnelEncoding, TunnelEnvelope, check_dynamic_anchor_ref_portability,
    check_json_limits, sha256_canonical_json, to_canonical_json, validate_manifest_value,
    validate_session_value, validate_session_with_composed_schema, validate_stream_frame_value,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Structured JSON error envelope emitted cleanly across the WASM FFI boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WasmErrorEnvelope {
    /// Machine-readable error code (for example `SCHEMA_VALIDATION_FAILED`).
    pub code: String,
    /// Discriminated architectural error category.
    pub kind: ErrorKind,
    /// Human-readable error detail.
    pub message: String,
    /// Optional RFC 6901 JSON Pointer or location path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Whether callers can safely retry or downgrade without irreversible corruption.
    pub recoverable: bool,
}

impl WasmErrorEnvelope {
    /// Constructs a [`WasmErrorEnvelope`] from a canonical [`Error`].
    #[must_use]
    pub fn from_schema_error(err: &Error) -> Self {
        Self {
            code: err.code.to_owned(),
            kind: err.kind,
            message: err.message.clone(),
            path: err.path.clone(),
            recoverable: matches!(err.kind, ErrorKind::LockContentionDeferred),
        }
    }

    /// Serializes the structured error envelope to compact JSON text.
    #[must_use]
    pub fn to_json_string(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| {
            r#"{"code":"SERIALIZE_ERROR","kind":"codec_error","message":"failed serializing error envelope","recoverable":false}"#.to_owned()
        })
    }
}

/// Deserialized document validation configuration mapped onto [`SchemaValidateOptions`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ValidateSessionInputOptions {
    /// Allow documents declaring unregistered optional (`required: false`) extension URIs.
    #[serde(default)]
    pub allow_unresolved_optional_extensions: Option<bool>,
    /// Ignore unregistered `required: true` extensions during schema validation.
    #[serde(default)]
    pub allow_unknown_required_extensions: Option<bool>,
}

impl ValidateSessionInputOptions {
    fn into_schema_options(self) -> SchemaValidateOptions {
        let mut opts = SchemaValidateOptions::strict();
        if let Some(allow) = self.allow_unresolved_optional_extensions {
            opts = opts.with_allow_unresolved_optional_extensions(allow);
        }
        if let Some(allow) = self.allow_unknown_required_extensions {
            opts = opts.with_allow_unknown_required_extensions(allow);
        }
        opts
    }
}

/// Summary report returned after strict schema and extension validation passes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationReport {
    /// Always `true` when validation completes without errors.
    pub valid: bool,
    /// Validated `spec_version` from the root document.
    pub spec_version: String,
    /// Canonical `session.id`.
    pub session_id: String,
    /// Source harness declared in `session.origin.harness`.
    pub source_harness: HarnessName,
    /// Total declared `streams` count.
    pub stream_count: usize,
    /// Total normalized `entries` count.
    pub entry_count: usize,
    /// Non-required unregistered extension keys encountered safely.
    pub optional_unknown_extensions: Vec<String>,
}

/// Options accepted by [`traverse_active_branch`].
#[derive(Debug, Clone, Deserialize)]
pub struct TraverseBranchInputOptions {
    /// Target stream ID (`None` selects the primary or active root stream).
    #[serde(default)]
    pub stream_id: Option<String>,
    /// Whether `context_edit` omit/replace operations should be materialized (defaults to `true`).
    #[serde(default = "default_true")]
    pub apply_context_edits: bool,
    /// Whether compaction discontinuities cross `logical_parent_id` edges (defaults to `false`).
    #[serde(default)]
    pub follow_logical_parents: bool,
}

impl Default for TraverseBranchInputOptions {
    fn default() -> Self {
        Self {
            stream_id: None,
            apply_context_edits: true,
            follow_logical_parents: false,
        }
    }
}

const fn default_true() -> bool {
    true
}

/// JSON-deserializable mirror of [`TunnelPolicy`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TunnelPolicyDto {
    /// Wrap non-representable structures in an envelope on compatible tunneling hubs.
    Auto,
    /// Always encapsulate original state inside an `agent-session.envelope.v1` tunnel.
    Force,
    /// Disable tunneling; lower semantically even when degradations occur.
    #[serde(alias = "never")]
    Disabled,
}

impl From<TunnelPolicyDto> for TunnelPolicy {
    fn from(dto: TunnelPolicyDto) -> Self {
        match dto {
            TunnelPolicyDto::Auto => Self::Auto,
            TunnelPolicyDto::Force => Self::Force,
            TunnelPolicyDto::Disabled => Self::Disabled,
        }
    }
}

/// JSON-serializable mirror of [`LowerOptions`].
#[derive(Debug, Clone, Deserialize)]
pub struct LowerOptionsDto {
    /// Destination harness identifier.
    pub target_harness: HarnessName,
    /// Refuse lowering if any semantic degradation would occur.
    #[serde(default)]
    pub strict_lossless: Option<bool>,
    /// Tunnel preservation behavior (`auto`, `force`, `disabled`).
    #[serde(default)]
    pub tunnel_policy: Option<TunnelPolicyDto>,
    /// Optional encoding used when creating tunnel envelopes.
    #[serde(default)]
    pub tunnel_encoding: Option<TunnelEncoding>,
    /// Bypass refusal on unknown `required: true` extensions during lowering.
    #[serde(default)]
    pub allow_unknown_required_extensions: Option<bool>,
    /// Evaluate lowering without side effects.
    #[serde(default)]
    pub dry_run: Option<bool>,
    /// Optional explicit RFC 3339 timestamp for synthesized tunnel entries.
    #[serde(default)]
    pub created_at: Option<String>,
}

impl From<LowerOptionsDto> for LowerOptions {
    fn from(dto: LowerOptionsDto) -> Self {
        let mut opts = Self::new(dto.target_harness);
        if let Some(strict) = dto.strict_lossless {
            opts.strict_lossless = strict;
        }
        if let Some(policy) = dto.tunnel_policy {
            opts.tunnel_policy = policy.into();
        }
        if let Some(enc) = dto.tunnel_encoding {
            opts.tunnel_encoding = enc;
        }
        if let Some(allow_req) = dto.allow_unknown_required_extensions {
            opts.allow_unknown_required_extensions = allow_req;
        }
        if let Some(dry_run) = dto.dry_run {
            opts.dry_run = dry_run;
        }
        if let Some(ts) = dto.created_at {
            opts.created_at = Some(ts);
        }
        opts
    }
}

/// JSON-serializable mirror of [`HandoffOptions`].
#[derive(Debug, Clone, Default, Deserialize)]
pub struct HandoffOptionsDto {
    /// Optional target harness used to compute predicted degradations.
    #[serde(default)]
    pub target_harness: Option<HarnessName>,
    /// Optional stream identifier overriding active leaf traversal.
    #[serde(default)]
    pub stream_id: Option<String>,
    /// Maximum recent entries to retain in handoff output.
    #[serde(default)]
    pub max_entries: Option<usize>,
    /// Whether reasoning blocks are retained inside handoff entries.
    #[serde(default)]
    pub include_reasoning: Option<bool>,
}

impl From<HandoffOptionsDto> for HandoffOptions {
    fn from(dto: HandoffOptionsDto) -> Self {
        let mut opts = Self::default();
        opts.target_harness = dto.target_harness;
        if dto.stream_id.is_some() {
            opts.stream_id = dto.stream_id;
        }
        if let Some(max) = dto.max_entries {
            opts.max_entries = max;
        }
        if let Some(inc) = dto.include_reasoning {
            opts.include_reasoning = inc;
        }
        opts
    }
}

/// JSON-deserializable mirror of [`RedactOptions`] with optional fields matching TS types.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RedactOptionsDto {
    /// Scrub API keys, tokens, PEM private keys, and custom bundle rules.
    #[serde(default)]
    pub redact_secrets: Option<bool>,
    /// Normalize `/home/<user>` and `/Users/<user>` segments to `/home/<redacted>`.
    #[serde(default)]
    pub redact_home_paths: Option<bool>,
    /// Strip cryptographic reasoning `signature`, `encrypted_content`, and `raw_thinking` blocks.
    #[serde(default)]
    pub strip_crypto_reasoning: Option<bool>,
    /// Clear verbatim `origin.raw` and `origin.raw_protobuf_b64` carrier payloads for safe sharing.
    #[serde(default)]
    pub strip_raw_origins: Option<bool>,
}

impl From<RedactOptionsDto> for RedactOptions {
    fn from(dto: RedactOptionsDto) -> Self {
        let mut opts = Self::default();
        if let Some(v) = dto.redact_secrets {
            opts.redact_secrets = v;
        }
        if let Some(v) = dto.redact_home_paths {
            opts.redact_home_paths = v;
        }
        if let Some(v) = dto.strip_crypto_reasoning {
            opts.strip_crypto_reasoning = v;
        }
        if let Some(v) = dto.strip_raw_origins {
            opts.strip_raw_origins = v;
        }
        opts
    }
}

/// JSON-serializable mirror of [`CodecDecodeOutput`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodecDecodeOutputDto {
    /// Canonical IR session decoded from native storage bundles.
    pub session: AgentSession,
    /// Fidelity and degradation summary attached to the decoded session if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fidelity_report: Option<FidelityReport>,
}

impl From<CodecDecodeOutput> for CodecDecodeOutputDto {
    fn from(out: CodecDecodeOutput) -> Self {
        let fidelity_report = out.session.fidelity_report.clone();
        Self {
            session: out.session,
            fidelity_report,
        }
    }
}

/// JSON-serializable mirror of [`CodecEncodeOutput<NativeSessionPayload>`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CodecEncodeOutputDto {
    /// Encoded native bundle payload targeting the requested harness.
    pub native: NativeSessionPayload,
    /// Recorded fidelity and degradation summary produced during encoding.
    pub fidelity_report: FidelityReport,
}

impl From<CodecEncodeOutput<NativeSessionPayload>> for CodecEncodeOutputDto {
    fn from(out: CodecEncodeOutput<NativeSessionPayload>) -> Self {
        Self {
            native: out.native,
            fidelity_report: out.fidelity_report,
        }
    }
}

/// JSON-serializable mirror of [`IncompleteTail`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IncompleteTailDto {
    /// Byte offset where the un-terminated frame begins.
    pub offset: u64,
    /// Trailing un-terminated byte count buffered cleanly.
    pub buffered_bytes: usize,
}

impl From<IncompleteTail> for IncompleteTailDto {
    fn from(tail: IncompleteTail) -> Self {
        Self {
            offset: tail.offset,
            buffered_bytes: tail.buffered_bytes,
        }
    }
}

/// JSON-serializable mirror of [`DecodedStreamBatch`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecodedStreamBatchDto {
    /// Complete validated frames emitted from this chunk.
    pub frames: Vec<StreamFrame>,
    /// Un-terminated trailing line metadata when waiting on more bytes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_tail: Option<IncompleteTailDto>,
}

impl From<DecodedStreamBatch> for DecodedStreamBatchDto {
    fn from(batch: DecodedStreamBatch) -> Self {
        Self {
            frames: batch.frames,
            incomplete_tail: batch.incomplete_tail.map(IncompleteTailDto::from),
        }
    }
}

/// JSON-serializable mirror of [`ActiveBranchView`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ActiveBranchViewDto {
    /// Selected execution stream metadata.
    pub stream: ExecutionStream,
    /// Ordered entries on the active leaf lineage after optional context edits.
    pub entries: Vec<SessionEntry>,
    /// IDs of entries suppressed by `context_edit` `omit` actions.
    pub omitted_entry_ids: Vec<String>,
    /// IDs of entries rewritten by `context_edit` `replace` actions.
    pub replaced_entry_ids: Vec<String>,
}

impl From<ActiveBranchView> for ActiveBranchViewDto {
    fn from(view: ActiveBranchView) -> Self {
        Self {
            stream: view.stream,
            entries: view.entries,
            omitted_entry_ids: view.omitted_entry_ids,
            replaced_entry_ids: view.replaced_entry_ids,
        }
    }
}

/// JSON-serializable mirror of [`PeerSnapshot`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PeerSnapshotDto {
    /// Peer harness identifier.
    pub harness: HarnessName,
    /// Latest cursor persisted for this peer.
    #[serde(default)]
    pub observed_cursor: SyncCursor,
    /// Observed native row count (used for Strix destructive-compaction checks).
    #[serde(default)]
    pub observed_row_count: Option<u64>,
    /// Observed first row identifier.
    #[serde(default)]
    pub observed_first_row_id: Option<NativeRowId>,
    /// Observed hash of the first native row.
    #[serde(default)]
    pub observed_first_row_hash: Option<String>,
    /// Newly tailed native entries from this peer.
    #[serde(default)]
    pub inbound_entries: Vec<SessionEntry>,
    /// Base canonical entry ID preceding `inbound_entries` for divergence checks.
    #[serde(default)]
    pub base_canonical_entry_id: Option<String>,
    /// Observation timestamp (RFC 3339).
    pub observed_at: String,
}

impl From<PeerSnapshotDto> for PeerSnapshot {
    fn from(dto: PeerSnapshotDto) -> Self {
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

/// JSON-serializable mirror of [`ProjectionRecord`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectionRecordDto {
    /// Source canonical entry ID projected to `target_harness`.
    pub canonical_entry_id: String,
    /// Destination harness where `projected_native_id` lives.
    pub target_harness: HarnessName,
    /// Native row/message UUID minted by the target harness.
    pub projected_native_id: String,
    /// Content hash matching `entry_content_fingerprint`.
    pub projected_content_hash: String,
}

impl From<ProjectionRecordDto> for ProjectionRecord {
    fn from(dto: ProjectionRecordDto) -> Self {
        Self {
            canonical_entry_id: dto.canonical_entry_id,
            target_harness: dto.target_harness,
            projected_native_id: dto.projected_native_id,
            projected_content_hash: dto.projected_content_hash,
        }
    }
}

/// JSON-deserializable projection ledger input accepting either `{ "records": [...] }` or `[...]`.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum ProjectionLedgerInput {
    Object { records: Vec<ProjectionRecordDto> },
    Array(Vec<ProjectionRecordDto>),
}

/// JSON-serializable mirror of [`SyncAction`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SyncActionDto {
    /// Record a destructive compaction epoch bump observed from a SQLite harness.
    AppendCompactionEpoch {
        /// Peer harness where compaction rewrite occurred.
        harness: HarnessName,
        /// Previous compaction epoch before rewrite.
        previous_epoch: u64,
        /// Incremented compaction epoch counter.
        new_epoch: u64,
        /// Canonical `compaction` boundary entry synthesized for the hub timeline.
        entry: SessionEntry,
    },
    /// Ingest a non-echo peer entry onto the canonical timeline.
    IngestCanonicalEntry {
        /// Canonicalized inbound session entry.
        entry: SessionEntry,
    },
    /// Fork concurrent non-echo entries into an explicit branch stream.
    ForkDivergentBranch {
        /// Peer harness whose divergent writes triggered branch creation.
        harness: HarnessName,
        /// Newly synthesized fork branch stream metadata.
        new_stream: ExecutionStream,
        /// Entries re-parented onto `new_stream`.
        attached_entries: Vec<SessionEntry>,
    },
    /// Project an ingested canonical entry onto another target harness.
    ProjectEntryToTarget {
        /// Destination peer harness receiving the projected entry.
        target_harness: HarnessName,
        /// Canonical entry to project outward.
        canonical_entry: SessionEntry,
        /// Content fingerprint to record in the ledger after native projection mints a new ID.
        canonical_content_hash: String,
    },
    /// Advance a harness's monotonic `SyncCursor`.
    AdvanceCursor {
        /// Harness whose cursor advanced.
        harness: HarnessName,
        /// Updated cursor position.
        cursor: SyncCursor,
    },
    /// Forward-compatible fallback for unrecognized future `SyncAction` variants.
    Other {
        /// Debug description of the unrecognized action.
        detail: String,
    },
}

impl From<SyncAction> for SyncActionDto {
    fn from(action: SyncAction) -> Self {
        match action {
            SyncAction::AppendCompactionEpoch {
                harness,
                previous_epoch,
                new_epoch,
                entry,
            } => Self::AppendCompactionEpoch {
                harness,
                previous_epoch,
                new_epoch,
                entry,
            },
            SyncAction::IngestCanonicalEntry { entry } => Self::IngestCanonicalEntry { entry },
            SyncAction::ForkDivergentBranch {
                harness,
                new_stream,
                attached_entries,
            } => Self::ForkDivergentBranch {
                harness,
                new_stream,
                attached_entries,
            },
            SyncAction::ProjectEntryToTarget {
                target_harness,
                canonical_entry,
                canonical_content_hash,
            } => Self::ProjectEntryToTarget {
                target_harness,
                canonical_entry,
                canonical_content_hash,
            },
            SyncAction::AdvanceCursor { harness, cursor } => {
                Self::AdvanceCursor { harness, cursor }
            }
            other => Self::Other {
                detail: format!("{other:?}"),
            },
        }
    }
}

/// JSON-serializable mirror of [`SyncPlan`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SyncPlanDto {
    /// Ordered synchronization steps computed cleanly without side effects.
    pub actions: Vec<SyncActionDto>,
    /// Number of echoed peer entries suppressed via cursor or projection ledger checks.
    pub echoed_suppressed: usize,
    /// `true` when zero actions remain after echo suppression.
    pub is_noop: bool,
}

impl From<SyncPlan> for SyncPlanDto {
    fn from(plan: SyncPlan) -> Self {
        Self {
            actions: plan.actions.into_iter().map(SyncActionDto::from).collect(),
            echoed_suppressed: plan.echoed_suppressed,
            is_noop: plan.is_noop,
        }
    }
}

/// Result pair returned by [`lower_session`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LowerSessionResult {
    /// Lowered canonical IR document for the requested target harness.
    pub session: AgentSession,
    /// Recorded lossless/tunneled/lossy fidelity summary.
    pub fidelity_report: FidelityReport,
}

/// Result pair returned by [`redact_session`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RedactSessionResult {
    /// Sanitized session safe for export or recall.
    pub session: AgentSession,
    /// Summary of patterns and cryptographic fields scrubbed.
    pub summary: RedactionSummary,
}

/// Pure testable registry holding compiled schemas, manifests, crosswalks, and redaction rules.
pub struct CoreSessionRegistry {
    schema_registry: ExtensionRegistry,
    mapper: DeclarativeMapper,
    redactor: Redactor,
    limits: ResourceLimits,
}

impl Default for CoreSessionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreSessionRegistry {
    /// Creates an empty registry initialized with default built-in schemas, limits, and redaction rules.
    #[must_use]
    pub fn new() -> Self {
        Self {
            schema_registry: ExtensionRegistry::new(),
            mapper: DeclarativeMapper::new(),
            redactor: Redactor::with_builtin_rules(),
            limits: ResourceLimits::new(),
        }
    }

    /// Registers a `HarnessExtensionManifest` into both schema and declarative mapper registries.
    pub fn register_manifest_json(
        &mut self,
        manifest_json: &str,
        source_uri: Option<&str>,
        expected_sha256: Option<&str>,
    ) -> Result<HarnessExtensionManifest, Error> {
        let val = parse_bounded_json(manifest_json, &self.limits, "MANIFEST_INVALID_JSON")?;
        if let Some(sha) = expected_sha256 {
            let actual = sha256_canonical_json(&val)?;
            if actual != sha.to_ascii_lowercase() {
                return Err(Error::integrity(
                    "MANIFEST_SHA256_MISMATCH",
                    format!("manifest SHA-256 mismatch: expected {sha}, computed {actual}"),
                ));
            }
        }
        let manifest = validate_manifest_value(&val, &self.schema_registry, &self.limits)?;
        self.mapper.register_manifest(manifest.clone())?;
        self.schema_registry
            .register_manifest(source_uri, manifest.clone())?;
        Ok(manifest)
    }

    /// Registers a Draft 2020-12 schema (for `$dynamicAnchor` composition or local `$ref` lookup) offline.
    pub fn register_schema_json(
        &mut self,
        uri: &str,
        schema_json: &str,
        expected_sha256: Option<&str>,
    ) -> Result<(), Error> {
        let val = parse_bounded_json(schema_json, &self.limits, "SCHEMA_INVALID_JSON")?;
        check_dynamic_anchor_ref_portability(&val)?;
        if let Some(sha) = expected_sha256 {
            let actual = sha256_canonical_json(&val)?;
            if actual != sha.to_ascii_lowercase() {
                return Err(Error::integrity(
                    "SCHEMA_SHA256_MISMATCH",
                    format!("schema SHA-256 mismatch: expected {sha}, computed {actual}"),
                ));
            }
        }
        let _ = self
            .schema_registry
            .register_schema_str(uri, schema_json, expected_sha256)?;
        Ok(())
    }

    /// Stages a declarative `crossmap` crosswalk JSON spec locally under `spec_uri` for offline manifest use.
    pub fn stage_crosswalk_json(&mut self, spec_uri: &str, spec_json: &str) -> Result<(), Error> {
        let val = parse_bounded_json(spec_json, &self.limits, "CROSSWALK_INVALID_JSON")?;
        self.mapper.stage_spec(spec_uri, val)
    }

    /// Appends a JSON `RedactionPatternBundle` (object with `rules` or rule array) to the registry's sanitizer.
    pub fn add_redaction_bundle_json(&mut self, bundle_json: &str) -> Result<(), Error> {
        self.redactor.add_bundle_json(bundle_json)
    }

    /// Validates an `AgentSession` document using registered manifests and optional composed schema URI.
    pub fn validate_session(
        &self,
        doc_json: &str,
        composed_schema_uri: Option<&str>,
        opts_json: Option<&str>,
    ) -> Result<ValidationReport, Error> {
        let val = parse_bounded_json(doc_json, &self.limits, "DOCUMENT_INVALID_JSON")?;
        let opts = match opts_json {
            Some(s) if !s.trim().is_empty() && s.trim() != "null" => {
                serde_json::from_str::<ValidateSessionInputOptions>(s)
                    .map_err(|err| {
                        Error::validation(
                            "INVALID_VALIDATE_OPTIONS",
                            format!("invalid validation options: {err}"),
                        )
                    })?
                    .into_schema_options()
            }
            _ => SchemaValidateOptions::strict(),
        };

        if let Some(uri) = composed_schema_uri {
            let schema = self.schema_registry.get_schema(uri).ok_or_else(|| {
                Error::validation(
                    "COMPOSED_SCHEMA_NOT_REGISTERED",
                    format!("composed schema URI '{uri}' is not registered offline"),
                )
            })?;
            validate_session_with_composed_schema(
                &val,
                schema,
                &self.schema_registry,
                &self.limits,
            )?;
        }
        validate_session_value(&val, &self.schema_registry, &opts, &self.limits)?;

        let session: AgentSession = serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "SESSION_DESERIALIZE_ERROR",
                format!("failed parsing validated AgentSession: {err}"),
            )
        })?;
        let optional_unknown_extensions = enforce_required_extensions(
            &session,
            &self.mapper,
            Some(&self.schema_registry),
            opts.allow_unknown_required_extensions,
        )?;

        Ok(ValidationReport {
            valid: true,
            spec_version: session.spec_version,
            session_id: session.session.id,
            source_harness: session.session.origin.harness,
            stream_count: session.streams.len(),
            entry_count: session.entries.len(),
            optional_unknown_extensions,
        })
    }

    /// Validates one [`StreamFrame`] using registered manifests and optional composed stream schema URI.
    pub fn validate_stream_frame(
        &self,
        frame_json: &str,
        composed_stream_schema_uri: Option<&str>,
    ) -> Result<StreamFrame, Error> {
        let val = parse_bounded_json(frame_json, &self.limits, "STREAM_FRAME_INVALID_JSON")?;
        let composed = match composed_stream_schema_uri {
            Some(uri) => {
                let schema = self.schema_registry.get_schema(uri).ok_or_else(|| {
                    Error::validation(
                        "COMPOSED_STREAM_SCHEMA_NOT_REGISTERED",
                        format!("composed stream schema URI '{uri}' is not registered offline"),
                    )
                })?;
                Some(schema)
            }
            None => None,
        };
        validate_stream_frame_value(&val, composed, &self.schema_registry, &self.limits)?;
        serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "STREAM_FRAME_DESERIALIZE_ERROR",
                format!("failed parsing validated StreamFrame: {err}"),
            )
        })
    }

    /// Encodes a canonical [`AgentSession`] into a target harness's native bundle using this registry.
    pub fn encode_native_transcript(
        &self,
        session_json: &str,
        target_harness: &str,
        opts_json: Option<&str>,
    ) -> Result<CodecEncodeOutputDto, Error> {
        let session = parse_session(session_json, &self.limits)?;
        let target = parse_builtin_harness(target_harness)?;
        let options = parse_lower_options_for_target(target.as_str(), opts_json)?;
        codecs_encode(
            &session,
            target,
            &options,
            &self.schema_registry,
            &self.limits,
        )
        .map(CodecEncodeOutputDto::from)
    }

    /// Converts either a canonical [`AgentSession`] or a [`NativeSessionPayload`] into `target_harness` native structures.
    pub fn convert_session(
        &self,
        input_json: &str,
        target_harness: &str,
        opts_json: Option<&str>,
    ) -> Result<CodecEncodeOutputDto, Error> {
        let val = parse_bounded_json(input_json, &self.limits, "INPUT_INVALID_JSON")?;
        let target = parse_builtin_harness(target_harness)?;
        let options = parse_lower_options_for_target(target.as_str(), opts_json)?;
        if val.get("spec_version").is_some() {
            let session: AgentSession = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_AGENT_SESSION",
                    format!("AgentSession failed deserialization: {err}"),
                )
            })?;
            codecs_encode(
                &session,
                target,
                &options,
                &self.schema_registry,
                &self.limits,
            )
            .map(CodecEncodeOutputDto::from)
        } else {
            let payload: NativeSessionPayload = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_NATIVE_PAYLOAD",
                    format!("NativeSessionPayload failed deserialization: {err}"),
                )
            })?;
            codecs_convert(
                &payload,
                target,
                &options,
                &self.schema_registry,
                &self.limits,
            )
            .map(CodecEncodeOutputDto::from)
        }
    }

    /// Lowers or tunnels an [`AgentSession`] targeting `options` using registered manifests.
    pub fn lower_session(
        &self,
        session_json: &str,
        target_or_opts: &str,
    ) -> Result<LowerSessionResult, Error> {
        let session = parse_session(session_json, &self.limits)?;
        let options = parse_lower_options(target_or_opts)?;
        let (lowered, fidelity_report) =
            core_lower_session(&session, &options, &self.schema_registry)?;
        Ok(LowerSessionResult {
            session: lowered,
            fidelity_report,
        })
    }

    /// Extracts a structured [`HandoffBundle`] using registered manifests for degradation prediction.
    pub fn build_handoff(
        &self,
        session_json: &str,
        opts_json: Option<&str>,
    ) -> Result<HandoffBundle, Error> {
        let session = parse_session(session_json, &self.limits)?;
        let options = parse_handoff_options(opts_json)?;
        core_build_handoff(&session, &options, &self.schema_registry)
    }

    /// Redacts secrets, home paths, and cryptographic blocks using built-in + bundled registry rules.
    pub fn redact_session(
        &self,
        session_json: &str,
        opts_json: Option<&str>,
    ) -> Result<RedactSessionResult, Error> {
        let session = parse_session(session_json, &self.limits)?;
        let options = parse_redact_options(opts_json)?;
        let (sanitized, summary) = self.redactor.redact_session(&session, &options)?;
        Ok(RedactSessionResult {
            session: sanitized,
            summary,
        })
    }

    /// Checks `session.extensions` for unregistered `required: true` declarations.
    pub fn enforce_required_extensions(
        &self,
        session_json: &str,
        allow_lossy_override: bool,
    ) -> Result<Vec<String>, Error> {
        let session = parse_session(session_json, &self.limits)?;
        enforce_required_extensions(
            &session,
            &self.mapper,
            Some(&self.schema_registry),
            allow_lossy_override,
        )
    }

    /// Applies an extension's registered declarative `crossmap` mapping from native format into IR shape.
    pub fn map_native_to_ir(
        &self,
        harness_id: &str,
        scope_str: &str,
        native_json: &str,
    ) -> Result<Value, Error> {
        let scope = parse_mapping_scope(scope_str)?;
        let native = parse_bounded_json(native_json, &self.limits, "NATIVE_DOC_INVALID_JSON")?;
        self.mapper.map_native_to_ir(harness_id, scope, &native)
    }

    /// Applies an extension's inverse declarative `crossmap` mapping from IR shape back into native format.
    pub fn map_ir_to_native(
        &self,
        harness_id: &str,
        scope_str: &str,
        ir_json: &str,
    ) -> Result<Value, Error> {
        let scope = parse_mapping_scope(scope_str)?;
        let ir_doc = parse_bounded_json(ir_json, &self.limits, "IR_DOC_INVALID_JSON")?;
        self.mapper.map_ir_to_native(harness_id, scope, &ir_doc)
    }

    /// Resolves a native tool identifier to its [`CanonicalToolName`] using a registered manifest.
    #[must_use]
    pub fn resolve_tool_to_canonical(
        &self,
        harness_id: &str,
        native_tool: &str,
    ) -> Option<CanonicalToolName> {
        self.mapper
            .resolve_tool_to_canonical(harness_id, native_tool)
    }

    /// Resolves a canonical tool name to the harness's primary native tool identifier.
    #[must_use]
    pub fn resolve_tool_to_native(&self, harness_id: &str, canonical_tool: &str) -> Option<String> {
        self.mapper
            .resolve_tool_to_native(harness_id, canonical_tool)
    }
}

/// Pure testable wrapper around [`StreamDecoder`].
pub struct CoreStreamDecoder {
    inner: StreamDecoder,
}

impl Default for CoreStreamDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl CoreStreamDecoder {
    /// Creates a bounded streaming JSONL frame decoder with canonical resource limits.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: StreamDecoder::new(ResourceLimits::new()),
        }
    }

    /// Feeds one raw chunk into the buffer, returning complete frames and soft tail metadata.
    pub fn push_chunk(&mut self, chunk: &str) -> Result<DecodedStreamBatchDto, Error> {
        self.inner
            .push_chunk(chunk.as_bytes())
            .map(DecodedStreamBatchDto::from)
    }

    /// Reports buffered un-terminated trailing line metadata, if any.
    #[must_use]
    pub fn incomplete_tail(&self) -> Option<IncompleteTailDto> {
        self.inner.incomplete_tail().map(IncompleteTailDto::from)
    }
}

// ---------------------------------------------------------------------------
// 13 Primary Stateless Functions + Extended Tier-1 Portable Operations
// ---------------------------------------------------------------------------

/// 1. Validates an `AgentSession` document strictly offline against default schemas.
pub fn validate_session(
    doc_json: &str,
    opts_json: Option<&str>,
) -> Result<ValidationReport, Error> {
    CoreSessionRegistry::new().validate_session(doc_json, None, opts_json)
}

/// 2. Validates a `HarnessExtensionManifest` offline including embedded Draft 2020-12 sub-schemas.
pub fn validate_manifest(manifest_json: &str) -> Result<HarnessExtensionManifest, Error> {
    let limits = ResourceLimits::new();
    let registry = ExtensionRegistry::new();
    let val = parse_bounded_json(manifest_json, &limits, "MANIFEST_INVALID_JSON")?;
    validate_manifest_value(&val, &registry, &limits)
}

/// 3. Validates a single [`StreamFrame`] offline against `agent-session-stream.schema.json`.
pub fn validate_stream_frame(frame_json: &str) -> Result<StreamFrame, Error> {
    CoreSessionRegistry::new().validate_stream_frame(frame_json, None)
}

/// 4. Decodes an in-memory [`NativeSessionPayload`] into canonical IR and fidelity diagnostics.
pub fn decode_native_transcript(payload_json: &str) -> Result<CodecDecodeOutputDto, Error> {
    let limits = ResourceLimits::new();
    let payload = parse_native_payload(payload_json, &limits)?;
    codecs_decode(&payload, &limits).map(CodecDecodeOutputDto::from)
}

/// 5. Encodes a canonical [`AgentSession`] into a target harness's native payload bundle.
pub fn encode_native_transcript(
    session_json: &str,
    target_harness: &str,
    opts_json: Option<&str>,
) -> Result<CodecEncodeOutputDto, Error> {
    CoreSessionRegistry::new().encode_native_transcript(session_json, target_harness, opts_json)
}

/// 6. Converts either an [`AgentSession`] or [`NativeSessionPayload`] into another harness's native bundle.
pub fn convert_session(
    input_json: &str,
    target_harness: &str,
    opts_json: Option<&str>,
) -> Result<CodecEncodeOutputDto, Error> {
    CoreSessionRegistry::new().convert_session(input_json, target_harness, opts_json)
}

/// Lowers or tunnels an [`AgentSession`] for `options` (object JSON or harness string).
pub fn lower_session(
    session_json: &str,
    target_or_opts: &str,
) -> Result<LowerSessionResult, Error> {
    CoreSessionRegistry::new().lower_session(session_json, target_or_opts)
}

/// Traverses the active branch of a session applying optional `context_edit` records and logical links.
pub fn traverse_active_branch(
    session_json: &str,
    opts_json: Option<&str>,
) -> Result<ActiveBranchViewDto, Error> {
    let limits = ResourceLimits::new();
    let session = parse_session(session_json, &limits)?;
    let opts = match opts_json {
        Some(s) if !s.trim().is_empty() && s.trim() != "null" => {
            serde_json::from_str::<TraverseBranchInputOptions>(s).map_err(|err| {
                Error::validation(
                    "INVALID_TRAVERSE_OPTIONS",
                    format!("invalid traverse options: {err}"),
                )
            })?
        }
        _ => TraverseBranchInputOptions::default(),
    };
    core_traverse_branch(
        &session,
        opts.stream_id.as_deref(),
        opts.apply_context_edits,
        opts.follow_logical_parents,
    )
    .map(ActiveBranchViewDto::from)
}

/// 8. Computes normalized cross-harness transcript metrics (`user_request`, `tools_this_turn`, `latest_tool_call`).
pub fn query_transcript(
    session_json: &str,
    stream_id: Option<&str>,
) -> Result<TranscriptQueryResult, Error> {
    let limits = ResourceLimits::new();
    let session = parse_session(session_json, &limits)?;
    core_query_transcript(&session, stream_id)
}

/// 9. Extracts all [`PermissionEventEntry`] records across the session in sequence order.
pub fn extract_permission_events(session_json: &str) -> Result<Vec<PermissionEventEntry>, Error> {
    let limits = ResourceLimits::new();
    let session = parse_session(session_json, &limits)?;
    Ok(core_extract_permission_events(&session))
}

/// 10. Evaluates a `trilean-eval` predicate JSON tree against a slice of `SessionEntry` records.
pub fn filter_entries(
    entries_json: &str,
    predicate_json: &str,
) -> Result<Vec<SessionEntry>, Error> {
    let limits = ResourceLimits::new();
    let entries_val = parse_bounded_json(entries_json, &limits, "ENTRIES_INVALID_JSON")?;
    let entries: Vec<SessionEntry> = serde_json::from_value(entries_val).map_err(|err| {
        Error::validation(
            "INVALID_ENTRIES_ARRAY",
            format!("entries failed deserialization: {err}"),
        )
    })?;
    let pred = parse_bounded_json(predicate_json, &limits, "PREDICATE_INVALID_JSON")?;
    core_filter_entries(&entries, &pred)
}

/// 11. Computes structural and cursor deltas between two [`AgentSession`] snapshots.
pub fn diff_sessions(left_json: &str, right_json: &str) -> Result<SessionDiff, Error> {
    let limits = ResourceLimits::new();
    let left = parse_session(left_json, &limits)?;
    let right = parse_session(right_json, &limits)?;
    Ok(core_diff_sessions(&left, &right))
}

/// 12. Extracts a structured cross-harness [`HandoffBundle`] with predicted degradations.
pub fn build_handoff(session_json: &str, opts_json: Option<&str>) -> Result<HandoffBundle, Error> {
    CoreSessionRegistry::new().build_handoff(session_json, opts_json)
}

/// 13. Redacts secrets, home paths, and cryptographic reasoning fields with optional custom rule bundle JSON.
pub fn redact_session(
    session_json: &str,
    opts_json: Option<&str>,
    bundle_json: Option<&str>,
) -> Result<RedactSessionResult, Error> {
    let mut reg = CoreSessionRegistry::new();
    if let Some(bundle) = bundle_json
        && !bundle.trim().is_empty()
        && bundle.trim() != "null"
    {
        reg.add_redaction_bundle_json(bundle)?;
    }
    reg.redact_session(session_json, opts_json)
}

/// Computes an echo-free sync plan across peer snapshots using the Bidirectional Projection Ledger.
pub fn plan_delta_sync(
    session_json: &str,
    peers_json: &str,
    ledger_json: Option<&str>,
    policy_str: Option<&str>,
) -> Result<SyncPlanDto, Error> {
    let limits = ResourceLimits::new();
    let session = parse_session(session_json, &limits)?;
    let peers_val = parse_bounded_json(peers_json, &limits, "PEERS_INVALID_JSON")?;
    let peer_dtos: Vec<PeerSnapshotDto> = serde_json::from_value(peers_val).map_err(|err| {
        Error::validation(
            "INVALID_PEER_SNAPSHOTS",
            format!("peer snapshots failed deserialization: {err}"),
        )
    })?;
    let peers: Vec<PeerSnapshot> = peer_dtos.into_iter().map(PeerSnapshot::from).collect();

    let mut ledger = ProjectionLedger::new();
    if let Some(s) = ledger_json
        && !s.trim().is_empty()
        && s.trim() != "null"
    {
        let val = parse_bounded_json(s, &limits, "LEDGER_INVALID_JSON")?;
        let input: ProjectionLedgerInput = serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "INVALID_PROJECTION_LEDGER",
                format!("projection ledger failed deserialization: {err}"),
            )
        })?;
        let records = match input {
            ProjectionLedgerInput::Object { records } | ProjectionLedgerInput::Array(records) => {
                records
            }
        };
        for rec in records {
            ledger.record_projection(ProjectionRecord::from(rec));
        }
    }

    let policy = parse_conflict_policy(policy_str)?;
    core_plan_delta_sync(&session, &peers, &ledger, policy).map(SyncPlanDto::from)
}

/// Materializes an ordered JSON array (or JSONL text) of [`StreamFrame`]s into an [`AgentSession`].
pub fn materialize_stream_frames(frames_json_or_jsonl: &str) -> Result<AgentSession, Error> {
    let limits = ResourceLimits::new();
    let frames = parse_stream_frames_input(frames_json_or_jsonl, &limits)?;
    core_materialize_stream(&frames)
}

/// Performs atomic 7-frame stream compaction over [`StreamFrame`]s with optional archived tunnel.
pub fn compact_stream_frames(
    frames_json_or_jsonl: &str,
    archive_tunnel_json: Option<&str>,
) -> Result<Vec<StreamFrame>, Error> {
    let limits = ResourceLimits::new();
    let frames = parse_stream_frames_input(frames_json_or_jsonl, &limits)?;
    let tunnel = match archive_tunnel_json {
        Some(s) if !s.trim().is_empty() && s.trim() != "null" => {
            let val = parse_bounded_json(s, &limits, "TUNNEL_INVALID_JSON")?;
            let env: TunnelEnvelope = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_TUNNEL_ENVELOPE",
                    format!("tunnel envelope failed deserialization: {err}"),
                )
            })?;
            Some(env)
        }
        _ => None,
    };
    core_compact_stream(&frames, tunnel)
}

/// Unpacks and checksum-verifies an `agent-session.envelope.v1` [`TunnelEnvelope`] into an [`AgentSession`].
pub fn unpack_tunnel_envelope(envelope_json: &str) -> Result<AgentSession, Error> {
    let limits = ResourceLimits::new();
    let val = parse_bounded_json(envelope_json, &limits, "TUNNEL_INVALID_JSON")?;
    let env: TunnelEnvelope = serde_json::from_value(val).map_err(|err| {
        Error::validation(
            "INVALID_TUNNEL_ENVELOPE",
            format!("tunnel envelope failed deserialization: {err}"),
        )
    })?;
    core_unpack_tunnel(&env, &limits)
}

/// Computes the canonical content fingerprint of one [`SessionEntry`] for echo suppression.
pub fn entry_content_fingerprint(entry_json: &str) -> Result<String, Error> {
    let limits = ResourceLimits::new();
    let val = parse_bounded_json(entry_json, &limits, "ENTRY_INVALID_JSON")?;
    let entry: SessionEntry = serde_json::from_value(val).map_err(|err| {
        Error::validation(
            "INVALID_SESSION_ENTRY",
            format!("session entry failed deserialization: {err}"),
        )
    })?;
    core_entry_fingerprint(&entry)
}

/// Serializes any JSON value into deterministic RFC 8785 Canonical JSON text.
pub fn canonical_json(value_json: &str) -> Result<String, Error> {
    let limits = ResourceLimits::new();
    let val = parse_bounded_json(value_json, &limits, "VALUE_INVALID_JSON")?;
    to_canonical_json(&val)
}

/// Computes lowercase hex SHA-256 over the RFC 8785 Canonical JSON representation of a value.
pub fn sha256_canonical(value_json: &str) -> Result<String, Error> {
    let limits = ResourceLimits::new();
    let val = parse_bounded_json(value_json, &limits, "VALUE_INVALID_JSON")?;
    sha256_canonical_json(&val)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn check_raw_nesting_depth(raw: &str, max_depth: usize) -> Result<(), Error> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for b in raw.bytes() {
        if in_string {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_string = false;
            }
            continue;
        }
        match b {
            b'"' => in_string = true,
            b'{' | b'[' => {
                depth = depth.saturating_add(1);
                if depth > max_depth {
                    return Err(Error::resource_limit(
                        "MAX_NESTING_DEPTH_EXCEEDED",
                        format!("JSON nesting depth exceeds maximum allowed {max_depth}"),
                    ));
                }
            }
            b'}' | b']' => {
                depth = depth.saturating_sub(1);
            }
            _ => {}
        }
    }
    Ok(())
}

fn parse_bounded_json(
    raw: &str,
    limits: &ResourceLimits,
    code: &'static str,
) -> Result<Value, Error> {
    check_raw_nesting_depth(raw, limits.max_nesting_depth)?;
    let val: Value = serde_json::from_str(raw)
        .map_err(|err| Error::codec(code, format!("invalid JSON payload: {err}")))?;
    check_json_limits(&val, limits)?;
    Ok(val)
}

fn parse_session(session_json: &str, limits: &ResourceLimits) -> Result<AgentSession, Error> {
    let val = parse_bounded_json(session_json, limits, "SESSION_INVALID_JSON")?;
    serde_json::from_value(val).map_err(|err| {
        Error::validation(
            "INVALID_AGENT_SESSION",
            format!("AgentSession failed deserialization: {err}"),
        )
    })
}

fn parse_native_payload(
    payload_json: &str,
    limits: &ResourceLimits,
) -> Result<NativeSessionPayload, Error> {
    let val = parse_bounded_json(payload_json, limits, "NATIVE_PAYLOAD_INVALID_JSON")?;
    serde_json::from_value(val).map_err(|err| {
        Error::validation(
            "INVALID_NATIVE_PAYLOAD",
            format!("NativeSessionPayload failed deserialization: {err}"),
        )
    })
}

fn parse_stream_frames_input(
    frames_json_or_jsonl: &str,
    limits: &ResourceLimits,
) -> Result<Vec<StreamFrame>, Error> {
    let trimmed = frames_json_or_jsonl.trim();
    if trimmed.starts_with('[') {
        let val = parse_bounded_json(trimmed, limits, "STREAM_FRAMES_INVALID_JSON")?;
        return serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "INVALID_STREAM_FRAMES_ARRAY",
                format!("stream frames array failed deserialization: {err}"),
            )
        });
    }
    let mut decoder = CoreStreamDecoder::new();
    let batch = decoder.push_chunk(trimmed)?;
    if let Some(tail) = decoder.incomplete_tail() {
        let tail_check = decoder.push_chunk("\n")?;
        if decoder.incomplete_tail().is_some() {
            return Err(Error::codec(
                "INCOMPLETE_STREAM_TAIL",
                format!(
                    "trailing un-terminated stream frame at offset {} ({} bytes)",
                    tail.offset, tail.buffered_bytes
                ),
            ));
        }
        let mut combined = batch.frames;
        combined.extend(tail_check.frames);
        return Ok(combined);
    }
    Ok(batch.frames)
}

fn parse_builtin_harness(name: &str) -> Result<BuiltinHarness, Error> {
    let normalized = name.trim();
    BuiltinHarness::from_str_opt(normalized).ok_or_else(|| {
        Error::validation(
            "UNSUPPORTED_NATIVE_HARNESS",
            format!(
                "native codecs support built-in harnesses (codex, claude-code, agy, pi, t3code, strix, kilo); got '{name}'"
            ),
        )
    })
}

fn parse_lower_options(target_or_opts: &str) -> Result<LowerOptions, Error> {
    let trimmed = target_or_opts.trim();
    if trimmed.starts_with('{') {
        let dto = serde_json::from_str::<LowerOptionsDto>(trimmed).map_err(|err| {
            Error::validation(
                "INVALID_LOWER_OPTIONS",
                format!("invalid LowerOptions JSON: {err}"),
            )
        })?;
        return Ok(LowerOptions::from(dto));
    }
    let harness_str = if trimmed.starts_with('"') {
        serde_json::from_str::<String>(trimmed).map_err(|err| {
            Error::validation(
                "INVALID_HARNESS_NAME",
                format!("invalid harness string: {err}"),
            )
        })?
    } else {
        trimmed.to_owned()
    };
    let h = HarnessName::parse(harness_str)?;
    Ok(LowerOptions::new(h))
}

fn parse_lower_options_for_target(
    target_harness: &str,
    opts_json: Option<&str>,
) -> Result<LowerOptions, Error> {
    let target = HarnessName::parse(target_harness)?;
    match opts_json {
        Some(s) if !s.trim().is_empty() && s.trim() != "null" => {
            let mut val: Value = serde_json::from_str(s).map_err(|err| {
                Error::validation(
                    "INVALID_LOWER_OPTIONS",
                    format!("invalid LowerOptions JSON: {err}"),
                )
            })?;
            if let Value::Object(ref mut map) = val
                && !map.contains_key("target_harness")
            {
                map.insert(
                    "target_harness".to_owned(),
                    Value::String(target.as_str().to_owned()),
                );
            }
            let dto: LowerOptionsDto = serde_json::from_value(val).map_err(|err| {
                Error::validation(
                    "INVALID_LOWER_OPTIONS",
                    format!("invalid LowerOptions shape: {err}"),
                )
            })?;
            Ok(LowerOptions::from(dto))
        }
        _ => Ok(LowerOptions::new(target)),
    }
}

fn parse_handoff_options(opts_json: Option<&str>) -> Result<HandoffOptions, Error> {
    match opts_json {
        Some(s) if !s.trim().is_empty() && s.trim() != "null" => {
            let dto = serde_json::from_str::<HandoffOptionsDto>(s).map_err(|err| {
                Error::validation(
                    "INVALID_HANDOFF_OPTIONS",
                    format!("invalid HandoffOptions JSON: {err}"),
                )
            })?;
            Ok(HandoffOptions::from(dto))
        }
        _ => Ok(HandoffOptions::default()),
    }
}

fn parse_redact_options(opts_json: Option<&str>) -> Result<RedactOptions, Error> {
    match opts_json {
        Some(s) if !s.trim().is_empty() && s.trim() != "null" => {
            let dto = serde_json::from_str::<RedactOptionsDto>(s).map_err(|err| {
                Error::validation(
                    "INVALID_REDACT_OPTIONS",
                    format!("invalid RedactOptions JSON: {err}"),
                )
            })?;
            Ok(RedactOptions::from(dto))
        }
        _ => Ok(RedactOptions::default()),
    }
}

fn parse_conflict_policy(policy_str: Option<&str>) -> Result<ConflictPolicy, Error> {
    match policy_str.map(str::trim) {
        None | Some("" | "null" | "ForkBranch" | "fork_branch") => Ok(ConflictPolicy::ForkBranch),
        Some("StrictLinear" | "strict_linear") => Ok(ConflictPolicy::StrictLinear),
        Some(other) => Err(Error::validation(
            "INVALID_CONFLICT_POLICY",
            format!("unknown ConflictPolicy '{other}'; expected ForkBranch or StrictLinear"),
        )),
    }
}

fn parse_mapping_scope(scope: &str) -> Result<DeclarativeMappingScope, Error> {
    match scope.trim() {
        "session" => Ok(DeclarativeMappingScope::Session),
        "entry" => Ok(DeclarativeMappingScope::Entry),
        "harness_state" => Ok(DeclarativeMappingScope::HarnessState),
        "tool_call" => Ok(DeclarativeMappingScope::ToolCall),
        other => Err(Error::validation(
            "INVALID_MAPPING_SCOPE",
            format!(
                "unknown declarative mapping scope '{other}'; expected session, entry, harness_state, or tool_call"
            ),
        )),
    }
}
