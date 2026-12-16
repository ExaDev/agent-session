//! Tier-1 Profile A portable sans-I/O library engine (`wasm32`-clean).
//!
//! Covers document parsing/serialization, Draft 2020-12 `$dynamicRef` + two-pass manifest
//! validation, lossless codecs, semantic lowering & tunneling, delta sync planning, graph/query/diff
//! analytics, structured handoffs, and pluggable secret redaction with zero OS filesystem or network I/O.

use agent_session_codecs::{
    CodecDecodeOutput, CodecEncodeOutput, NativeSessionPayload, decode_native as codecs_decode,
    encode_native as codecs_encode,
};
use agent_session_core::{
    ActiveBranchView, ConflictPolicy, DecodedStreamBatch, HandoffBundle, HandoffOptions,
    IncompleteTail, LowerOptions, PeerSnapshot, ProjectionLedger, RedactOptions,
    RedactionPatternBundle, RedactionRule, RedactionSummary, Redactor, SessionDiff, StreamDecoder,
    SyncPlan, TranscriptQueryResult, TunnelPolicy, build_handoff as core_build_handoff,
    compact_stream_frames, diff_sessions as core_diff_sessions,
    extract_permission_events as core_extract_permission_events,
    filter_entries as core_filter_entries, list_streams as core_list_streams, lower_session,
    materialize_stream_frames, plan_delta_sync as core_plan_delta_sync,
    query_transcript as core_query_transcript,
    traverse_active_branch as core_traverse_active_branch,
};
use agent_session_mapper::{CodecHook, DeclarativeMapper, enforce_required_extensions};
use agent_session_schema::{
    AgentSession, BuiltinHarness, Error, ErrorKind, ExecutionStream, ExtensionRegistry,
    FidelityReport, HarnessExtensionManifest, HarnessName, PermissionEventEntry, ResourceLimits,
    SchemaValidateOptions, SessionEntry, StreamFrame, TunnelEnvelope,
    check_dynamic_anchor_ref_portability, check_json_limits, to_canonical_json,
    validate_manifest_value, validate_session_value, validate_session_with_composed_schema,
};
use serde_json::Value;
use std::fmt;

/// Serialization formatting options supported by [`PortableEngine::serialize_session`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum SerializeFormat {
    /// Minified single-line JSON output.
    Compact,
    /// Pretty-printed multi-line JSON output.
    #[default]
    Pretty,
    /// Deterministic RFC 8785 canonical JSON output suitable for cryptographic hashing.
    CanonicalRfc8785,
}

/// High-level conversion options accepted by [`PortableEngine::convert_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ConvertOptions {
    /// Destination harness slug (`codex`, `claude-code`, `agy`, `pi`, `t3code`, `strix`, `kilo`, or `x-*`).
    pub target_harness: HarnessName,
    /// Tunnel encapsulation policy (`Auto`, `Force`, `Disabled`) for lossless hub transport.
    pub tunnel_policy: TunnelPolicy,
    /// When `true`, refuses conversion with [`ErrorKind::StrictLosslessRefusal`] on any semantic degradation.
    pub strict_lossless: bool,
    /// When `true`, permits lossy continuation across unregistered `required: true` extensions.
    pub allow_unknown_required_extensions: bool,
    /// Optional privacy redaction pass executed cleanly before encoding targets.
    pub redact_options: Option<RedactOptions>,
    /// Evaluate lowering and native encoding without performing filesystem/database mutations.
    pub dry_run: bool,
}

impl ConvertOptions {
    /// Constructs default conversion options targeting `target_harness` with automatic tunneling.
    #[must_use]
    pub const fn new(target_harness: HarnessName) -> Self {
        Self {
            target_harness,
            tunnel_policy: TunnelPolicy::Auto,
            strict_lossless: false,
            allow_unknown_required_extensions: false,
            redact_options: None,
            dry_run: false,
        }
    }
}

/// Result produced by [`PortableEngine::convert_session`].
#[derive(Debug, Clone, PartialEq)]
pub struct ConvertOutput {
    /// Encoded built-in native payload bundle (`None` for non-built-in extension harnesses).
    pub payload: Option<NativeSessionPayload>,
    /// Resulting lowered canonical [`AgentSession`] document.
    pub canonical_session: AgentSession,
    /// Detailed lossless/degradation report recorded during conversion.
    pub fidelity_report: FidelityReport,
    /// Privacy redaction counters when [`ConvertOptions::redact_options`] was enabled.
    pub redaction_summary: Option<RedactionSummary>,
    /// True if executed as a non-mutating dry run.
    pub dry_run: bool,
}

/// Bounded streaming JSONL reader decoding chunks into validated [`StreamFrame`]s while reporting
/// partial EOF lines as soft [`IncompleteTail`] watermarks.
#[derive(Debug, Clone)]
pub struct StreamFrameReader {
    decoder: StreamDecoder,
    limits: ResourceLimits,
    last_tail: Option<IncompleteTail>,
}

impl Default for StreamFrameReader {
    fn default() -> Self {
        Self::new(ResourceLimits::default())
    }
}

impl StreamFrameReader {
    /// Creates a new [`StreamFrameReader`] enforcing `limits` (`max_frame_bytes`, `max_nesting_depth`, `max_array_length`).
    #[must_use]
    pub fn new(limits: ResourceLimits) -> Self {
        Self {
            decoder: StreamDecoder::new(limits.clone()),
            limits,
            last_tail: None,
        }
    }

    /// Feeds the next UTF-8 byte chunk and returns all complete frames plus any trailing [`IncompleteTail`].
    pub fn push_chunk(&mut self, chunk: &[u8]) -> Result<DecodedStreamBatch, Error> {
        let batch = self.decoder.push_chunk(chunk)?;
        self.last_tail = batch.incomplete_tail;
        Ok(batch)
    }

    /// Parses and bounds-checks a single complete JSONL [`StreamFrame`] line.
    pub fn parse_stream_frame(&self, line: &str) -> Result<StreamFrame, Error> {
        parse_stream_frame_bounded(line, &self.limits)
    }

    /// Returns the most recent soft [`IncompleteTail`] watermark emitted by [`StreamFrameReader::push_chunk`].
    #[must_use]
    pub const fn incomplete_tail(&self) -> Option<IncompleteTail> {
        self.last_tail
    }

    /// Materializes an ordered sequence of [`StreamFrame`]s into a full [`AgentSession`] document.
    pub fn materialize(frames: &[StreamFrame]) -> Result<AgentSession, Error> {
        materialize_stream_frames(frames)
    }

    /// Performs atomic 7-frame stream compaction optionally wrapping earlier history in a [`TunnelEnvelope`].
    pub fn compact(
        frames: &[StreamFrame],
        archive_tunnel: Option<TunnelEnvelope>,
    ) -> Result<Vec<StreamFrame>, Error> {
        compact_stream_frames(frames, archive_tunnel)
    }
}

/// Fluent builder constructing an immutable/configurable [`PortableEngine`] with offline extensions,
/// declarative crossmap specs, custom codecs, and pluggable redaction rules.
#[derive(Default)]
pub struct PortableEngineBuilder {
    limits: ResourceLimits,
    extensions: ExtensionRegistry,
    mapper: DeclarativeMapper,
    redactor: Redactor,
}

impl fmt::Debug for PortableEngineBuilder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortableEngineBuilder")
            .field("limits", &self.limits)
            .field("extensions", &self.extensions)
            .finish_non_exhaustive()
    }
}

impl PortableEngineBuilder {
    /// Creates a new [`PortableEngineBuilder`] pre-loaded with core Draft 2020-12 schemas and
    /// built-in secret redaction patterns.
    #[must_use]
    pub fn new() -> Self {
        Self {
            limits: ResourceLimits::default(),
            extensions: ExtensionRegistry::new(),
            mapper: DeclarativeMapper::new(),
            redactor: Redactor::with_builtin_rules(),
        }
    }

    /// Sets parsing, nesting depth, array length, frame byte, and decompression limits.
    #[must_use]
    pub fn with_limits(mut self, limits: ResourceLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Stages an offline JSON Schema string with optional lowercase SHA-256 verification.
    pub fn stage_schema_str(
        mut self,
        uri: impl Into<String>,
        raw_json: &str,
        expected_sha256: Option<&str>,
    ) -> Result<Self, Error> {
        let val = self
            .extensions
            .register_schema_str(uri, raw_json, expected_sha256)?;
        check_dynamic_anchor_ref_portability(&val)?;
        Ok(self)
    }

    /// Stages an offline JSON Schema [`Value`] under `uri` after verifying `$dynamicAnchor` portability.
    pub fn stage_schema_value(
        mut self,
        uri: impl Into<String>,
        schema: Value,
    ) -> Result<Self, Error> {
        check_dynamic_anchor_ref_portability(&schema)?;
        self.extensions.register_schema_value(uri, schema)?;
        Ok(self)
    }

    /// Pins a trusted SHA-256 digest for schema URI `uri`.
    #[must_use]
    pub fn pin_schema_sha256(mut self, uri: impl Into<String>, sha256: impl Into<String>) -> Self {
        self.extensions.pin_schema_sha256(uri, sha256);
        self
    }

    /// Pins a trusted SHA-256 digest for extension manifest key `key`.
    #[must_use]
    pub fn pin_manifest_sha256(
        mut self,
        key: impl Into<String>,
        sha256: impl Into<String>,
    ) -> Self {
        self.extensions.pin_manifest_sha256(key, sha256);
        self
    }

    /// Stages a `crossmap` declarative crosswalk JSON spec cleanly for offline manifest binding.
    pub fn register_declarative_mapper(
        mut self,
        spec_uri: impl Into<String>,
        crosswalk_spec: Value,
    ) -> Result<Self, Error> {
        self.mapper.stage_spec(spec_uri, crosswalk_spec)?;
        Ok(self)
    }

    /// Registers a [`HarnessExtensionManifest`] into both offline schema validation and declarative mapping.
    pub fn register_manifest(
        mut self,
        alias_uri: Option<&str>,
        manifest: HarnessExtensionManifest,
    ) -> Result<Self, Error> {
        let manifest_val = serde_json::to_value(&manifest).map_err(|err| {
            Error::validation(
                "MANIFEST_SERIALIZE_ERROR",
                format!("failed serializing extension manifest: {err}"),
            )
        })?;
        let validated = validate_manifest_value(&manifest_val, &self.extensions, &self.limits)?;
        self.extensions
            .register_manifest(alias_uri, validated.clone())?;
        self.mapper.register_manifest(validated)?;
        Ok(self)
    }

    /// Registers a host-supplied bidirectional [`CodecHook`] invoked by `"codec"` crosswalk rules.
    #[must_use]
    pub fn register_custom_codec(mut self, hook: impl CodecHook) -> Self {
        self.mapper.register_custom_codec(hook);
        self
    }

    /// Appends a compiled custom [`RedactionRule`] to the engine sanitizer.
    pub fn register_redaction_rule(mut self, rule: &RedactionRule) -> Result<Self, Error> {
        self.redactor.add_rule(rule)?;
        Ok(self)
    }

    /// Appends all regex rules contained inside `bundle` (for example `x-agent-comms` invite patterns).
    pub fn register_redaction_bundle(
        mut self,
        bundle: &RedactionPatternBundle,
    ) -> Result<Self, Error> {
        self.redactor.add_bundle(bundle)?;
        Ok(self)
    }

    /// Finalizes and returns the [`PortableEngine`].
    #[must_use]
    pub fn build(self) -> PortableEngine {
        PortableEngine {
            limits: self.limits,
            extensions: self.extensions,
            mapper: self.mapper,
            redactor: self.redactor,
        }
    }
}

/// Profile A sans-I/O Agent Session engine safe for WASM, edge runtimes, workers, and concurrent host threads.
pub struct PortableEngine {
    limits: ResourceLimits,
    extensions: ExtensionRegistry,
    mapper: DeclarativeMapper,
    redactor: Redactor,
}

impl fmt::Debug for PortableEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PortableEngine")
            .field("limits", &self.limits)
            .field("extensions", &self.extensions)
            .field("redactor", &self.redactor)
            .finish_non_exhaustive()
    }
}

impl Default for PortableEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl PortableEngine {
    /// Returns a [`PortableEngineBuilder`] for fluent offline configuration.
    #[must_use]
    pub fn builder() -> PortableEngineBuilder {
        PortableEngineBuilder::new()
    }

    /// Constructs a [`PortableEngine`] with default resource bounds and built-in schemas/redaction rules.
    #[must_use]
    pub fn new() -> Self {
        PortableEngineBuilder::new().build()
    }

    /// Returns the configured [`ResourceLimits`].
    #[must_use]
    pub const fn limits(&self) -> &ResourceLimits {
        &self.limits
    }

    /// Returns the offline [`ExtensionRegistry`].
    #[must_use]
    pub const fn extensions(&self) -> &ExtensionRegistry {
        &self.extensions
    }

    /// Returns the [`DeclarativeMapper`] binding `ExaDev/crossmap` and `ExaDev/trilean`.
    #[must_use]
    pub const fn mapper(&self) -> &DeclarativeMapper {
        &self.mapper
    }

    /// Returns the active [`Redactor`] sanitizer.
    #[must_use]
    pub const fn redactor(&self) -> &Redactor {
        &self.redactor
    }

    /// Stages an offline JSON Schema string with optional SHA-256 digest verification.
    pub fn stage_schema_str(
        &mut self,
        uri: impl Into<String>,
        raw_json: &str,
        expected_sha256: Option<&str>,
    ) -> Result<Value, Error> {
        let val = self
            .extensions
            .register_schema_str(uri, raw_json, expected_sha256)?;
        check_dynamic_anchor_ref_portability(&val)?;
        Ok(val)
    }

    /// Pins a trusted SHA-256 digest for schema URI `uri`.
    pub fn pin_schema_sha256(&mut self, uri: impl Into<String>, sha256: impl Into<String>) {
        self.extensions.pin_schema_sha256(uri, sha256);
    }

    /// Pins a trusted SHA-256 digest for manifest key `key`.
    pub fn pin_manifest_sha256(&mut self, key: impl Into<String>, sha256: impl Into<String>) {
        self.extensions.pin_manifest_sha256(key, sha256);
    }

    /// Registers a validated [`HarnessExtensionManifest`] into both offline validation and declarative mapping.
    pub fn register_manifest(
        &mut self,
        alias_uri: Option<&str>,
        manifest: HarnessExtensionManifest,
    ) -> Result<(), Error> {
        let manifest_val = serde_json::to_value(&manifest).map_err(|err| {
            Error::validation(
                "MANIFEST_SERIALIZE_ERROR",
                format!("failed serializing extension manifest: {err}"),
            )
        })?;
        let validated = validate_manifest_value(&manifest_val, &self.extensions, &self.limits)?;
        self.extensions
            .register_manifest(alias_uri, validated.clone())?;
        self.mapper.register_manifest(validated)?;
        Ok(())
    }

    /// Registers an offline `crossmap` crosswalk specification JSON document for declarative extensions.
    pub fn register_declarative_mapper(
        &mut self,
        spec_uri: impl Into<String>,
        crosswalk_spec: Value,
    ) -> Result<(), Error> {
        self.mapper.stage_spec(spec_uri, crosswalk_spec)
    }

    /// Registers a host-supplied [`CodecHook`] for custom `"codec"` crosswalk rules.
    pub fn register_custom_codec(&mut self, hook: impl CodecHook) {
        self.mapper.register_custom_codec(hook);
    }

    /// Appends a compiled custom [`RedactionRule`] to the engine sanitizer.
    pub fn register_redaction_rule(&mut self, rule: &RedactionRule) -> Result<(), Error> {
        self.redactor.add_rule(rule)
    }

    /// Appends all regex rules from a [`RedactionPatternBundle`] to the engine sanitizer.
    pub fn register_redaction_bundle(
        &mut self,
        bundle: &RedactionPatternBundle,
    ) -> Result<(), Error> {
        self.redactor.add_bundle(bundle)
    }

    // ── Document & Schema ───────────────────────────────────────────────────

    /// Parses and resource-bounds checks a raw JSON string into a canonical [`AgentSession`].
    pub fn parse_session(&self, json_str: &str) -> Result<AgentSession, Error> {
        check_raw_nesting_depth(json_str, self.limits.max_nesting_depth)?;
        let val: Value = serde_json::from_str(json_str).map_err(|err| {
            Error::codec(
                "SESSION_INVALID_JSON",
                format!("invalid AgentSession JSON: {err}"),
            )
        })?;
        check_json_limits(&val, &self.limits)?;
        serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "INVALID_AGENT_SESSION",
                format!("JSON document failed typed AgentSession deserialization: {err}"),
            )
        })
    }

    /// Parses and bounds-checks one complete JSONL stream line into a typed [`StreamFrame`].
    pub fn parse_stream_frame(&self, line: &str) -> Result<StreamFrame, Error> {
        parse_stream_frame_bounded(line, &self.limits)
    }

    /// Creates a stateful bounded [`StreamFrameReader`] honoring configured resource limits.
    #[must_use]
    pub fn stream_reader(&self) -> StreamFrameReader {
        StreamFrameReader::new(self.limits.clone())
    }

    /// Serializes an [`AgentSession`] as compact, pretty, or canonical RFC 8785 JSON.
    pub fn serialize_session(
        &self,
        session: &AgentSession,
        format: SerializeFormat,
    ) -> Result<String, Error> {
        match format {
            SerializeFormat::Compact => serde_json::to_string(session).map_err(|err| {
                Error::codec(
                    "SESSION_SERIALIZE_FAILED",
                    format!("failed serializing session compact JSON: {err}"),
                )
            }),
            SerializeFormat::Pretty => serde_json::to_string_pretty(session).map_err(|err| {
                Error::codec(
                    "SESSION_SERIALIZE_FAILED",
                    format!("failed serializing session pretty JSON: {err}"),
                )
            }),
            SerializeFormat::CanonicalRfc8785 => {
                let val = serde_json::to_value(session).map_err(|err| {
                    Error::codec(
                        "SESSION_SERIALIZE_FAILED",
                        format!("failed converting session to JSON value: {err}"),
                    )
                })?;
                to_canonical_json(&val)
            }
        }
    }

    /// Validates a typed [`AgentSession`] using Pass 1 core Draft 2020-12 and Pass 2 offline manifest rules.
    pub fn validate_session(
        &self,
        session: &AgentSession,
        options: &SchemaValidateOptions,
    ) -> Result<(), Error> {
        let val = serde_json::to_value(session).map_err(|err| {
            Error::codec(
                "SESSION_SERIALIZE_FAILED",
                format!("failed serializing session for validation: {err}"),
            )
        })?;
        self.validate_session_value(&val, options)
    }

    /// Validates a parsed [`Value`] using Pass 1 core Draft 2020-12 and Pass 2 offline manifest rules.
    pub fn validate_session_value(
        &self,
        doc: &Value,
        options: &SchemaValidateOptions,
    ) -> Result<(), Error> {
        validate_session_value(doc, &self.extensions, options, &self.limits)
    }

    /// Validates a parsed session [`Value`] directly against an explicit `$dynamicAnchor`-composed schema.
    pub fn validate_session_composed(
        &self,
        doc: &Value,
        composed_schema: &Value,
    ) -> Result<(), Error> {
        validate_session_with_composed_schema(doc, composed_schema, &self.extensions, &self.limits)
    }

    /// Validates a parsed `HarnessExtensionManifest` JSON [`Value`] offline including embedded sub-schemas.
    pub fn validate_manifest(
        &self,
        manifest_val: &Value,
    ) -> Result<HarnessExtensionManifest, Error> {
        validate_manifest_value(manifest_val, &self.extensions, &self.limits)
    }

    /// Composes a fresh offline [`ExtensionRegistry`] by staging explicit schema and manifest JSON texts
    /// with optional SHA-256 verification and zero network access.
    pub fn compose_extension_registry(
        &self,
        schemas: &[(&str, &str, Option<&str>)],
        manifests: &[(&str, &str, Option<&str>)],
    ) -> Result<ExtensionRegistry, Error> {
        let mut reg = self.extensions.clone();
        for &(uri, raw_json, expected_sha) in schemas {
            let val = reg.register_schema_str(uri, raw_json, expected_sha)?;
            check_dynamic_anchor_ref_portability(&val)?;
        }
        for &(alias_uri, raw_json, expected_sha) in manifests {
            let alias_opt = if alias_uri.trim().is_empty() {
                None
            } else {
                Some(alias_uri)
            };
            let manifest = reg.register_manifest_str(alias_opt, raw_json, expected_sha)?;
            let manifest_val = serde_json::to_value(&manifest).map_err(|err| {
                Error::validation(
                    "MANIFEST_SERIALIZE_ERROR",
                    format!("failed serializing staged manifest: {err}"),
                )
            })?;
            let _ = validate_manifest_value(&manifest_val, &reg, &self.limits)?;
        }
        Ok(reg)
    }

    // ── Codec, Conversion & Lowering ────────────────────────────────────────

    /// Decodes an in-memory native bundle across any of the 7 built-in harnesses.
    pub fn decode_native(
        &self,
        payload: &NativeSessionPayload,
    ) -> Result<CodecDecodeOutput, Error> {
        codecs_decode(payload, &self.limits)
    }

    /// Encodes a canonical [`AgentSession`] into a target built-in [`NativeSessionPayload`].
    pub fn encode_native(
        &self,
        session: &AgentSession,
        target: BuiltinHarness,
        options: &LowerOptions,
    ) -> Result<CodecEncodeOutput<NativeSessionPayload>, Error> {
        codecs_encode(session, target, options, &self.extensions, &self.limits)
    }

    /// Enforces `required: true` extension policies, applies optional redaction, and converts/lowers
    /// `session` per `options` cleanly in memory.
    pub fn convert_session(
        &self,
        session: &AgentSession,
        options: &ConvertOptions,
    ) -> Result<ConvertOutput, Error> {
        let _optional = enforce_required_extensions(
            session,
            &self.mapper,
            Some(&self.extensions),
            options.allow_unknown_required_extensions,
        )?;

        let (working_session, redaction_summary) = match &options.redact_options {
            Some(redact_opts) => {
                let (sanitized, summary) = self.redactor.redact_session(session, redact_opts)?;
                (sanitized, Some(summary))
            }
            None => (session.clone(), None),
        };

        let mut lower_opts = LowerOptions::new(options.target_harness.clone());
        lower_opts.tunnel_policy = options.tunnel_policy;
        lower_opts.strict_lossless = options.strict_lossless;
        lower_opts.allow_unknown_required_extensions = options.allow_unknown_required_extensions;
        lower_opts.dry_run = options.dry_run;

        match &options.target_harness {
            HarnessName::Builtin(target) => {
                let (canonical_session, report) =
                    lower_session(&working_session, &lower_opts, &self.extensions)?;
                let encoded = codecs_encode(
                    &working_session,
                    *target,
                    &lower_opts,
                    &self.extensions,
                    &self.limits,
                )?;
                Ok(ConvertOutput {
                    payload: Some(encoded.native),
                    canonical_session,
                    fidelity_report: encoded.fidelity_report.max_fidelity_with(report),
                    redaction_summary,
                    dry_run: options.dry_run,
                })
            }
            HarnessName::Extension(_) => {
                let (canonical_session, fidelity_report) =
                    lower_session(&working_session, &lower_opts, &self.extensions)?;
                Ok(ConvertOutput {
                    payload: None,
                    canonical_session,
                    fidelity_report,
                    redaction_summary,
                    dry_run: options.dry_run,
                })
            }
            other => Err(Error::validation(
                "UNSUPPORTED_TARGET_HARNESS",
                format!("unsupported conversion target harness '{other}'"),
            )),
        }
    }

    // ── Single-Mode Sync Planning ───────────────────────────────────────────

    /// Purely computes echo-suppressed bidirectional delta synchronization actions in memory.
    pub fn plan_delta_sync(
        &self,
        canonical: &AgentSession,
        peers: &[PeerSnapshot],
        ledger: &ProjectionLedger,
        conflict_policy: ConflictPolicy,
    ) -> Result<SyncPlan, Error> {
        core_plan_delta_sync(canonical, peers, ledger, conflict_policy)
    }

    // ── Graph, Query, Diff & Handoff ────────────────────────────────────────

    /// Resolves root-to-leaf entries along the selected (or active) stream lineage.
    pub fn traverse_active_branch(
        &self,
        session: &AgentSession,
        stream_id: Option<&str>,
        apply_context_edits: bool,
        follow_logical_parents: bool,
    ) -> Result<ActiveBranchView, Error> {
        core_traverse_active_branch(
            session,
            stream_id,
            apply_context_edits,
            follow_logical_parents,
        )
    }

    /// Lists all declared [`ExecutionStream`]s in canonical order.
    #[must_use]
    pub fn list_streams(&self, session: &AgentSession) -> Vec<ExecutionStream> {
        core_list_streams(session)
    }

    /// Extracts latest user request, per-turn tool invocations, and tool outcomes across harnesses.
    pub fn query_transcript(
        &self,
        session: &AgentSession,
        stream_id: Option<&str>,
    ) -> Result<TranscriptQueryResult, Error> {
        core_query_transcript(session, stream_id)
    }

    /// Extracts all canonical [`PermissionEventEntry`] audit records in sequence order.
    #[must_use]
    pub fn extract_permission_events(&self, session: &AgentSession) -> Vec<PermissionEventEntry> {
        core_extract_permission_events(session)
    }

    /// Filters canonical entries using an `ExaDev/trilean` three-valued predicate JSON tree.
    pub fn filter_entries(
        &self,
        entries: &[SessionEntry],
        trilean_predicate: &Value,
    ) -> Result<Vec<SessionEntry>, Error> {
        core_filter_entries(entries, trilean_predicate)
    }

    /// Computes a deterministic structural diff across two canonical [`AgentSession`] documents.
    #[must_use]
    pub fn diff_sessions(&self, left: &AgentSession, right: &AgentSession) -> SessionDiff {
        core_diff_sessions(left, right)
    }

    /// Builds a target-budgeted structured [`HandoffBundle`] summarizing context, plan, file deltas,
    /// and predicted conversion degradations.
    pub fn build_handoff(
        &self,
        session: &AgentSession,
        options: &HandoffOptions,
    ) -> Result<HandoffBundle, Error> {
        core_build_handoff(session, options, &self.extensions)
    }

    // ── Privacy & Redaction ─────────────────────────────────────────────────

    /// Sanitizes secrets, home directory paths, and optional cryptographic/raw carriers cleanly.
    pub fn redact_session(
        &self,
        session: &AgentSession,
        options: &RedactOptions,
    ) -> Result<(AgentSession, RedactionSummary), Error> {
        self.redactor.redact_session(session, options)
    }
}

trait MergeFidelityExt {
    fn max_fidelity_with(self, other: FidelityReport) -> FidelityReport;
}

impl MergeFidelityExt for FidelityReport {
    fn max_fidelity_with(mut self, other: FidelityReport) -> FidelityReport {
        if self.degradations.is_empty() && !other.degradations.is_empty() {
            self.lossless = other.lossless;
            self.degradations = other.degradations;
        }
        self
    }
}

fn check_raw_nesting_depth(raw: &str, max_depth: usize) -> Result<(), Error> {
    let mut depth: usize = 0;
    let mut in_string = false;
    let mut escaped = false;
    for &b in raw.as_bytes() {
        if in_string {
            if escaped {
                escaped = false;
                continue;
            }
            match b {
                b'\\' => escaped = true,
                b'"' => in_string = false,
                _ => {}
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

fn parse_stream_frame_bounded(line: &str, limits: &ResourceLimits) -> Result<StreamFrame, Error> {
    let trimmed = line.trim();
    if trimmed.len() > limits.max_frame_bytes {
        return Err(Error::resource_limit(
            "MAX_FRAME_BYTES_EXCEEDED",
            format!(
                "stream frame length ({} bytes) exceeds max_frame_bytes ({})",
                trimmed.len(),
                limits.max_frame_bytes
            ),
        ));
    }
    check_raw_nesting_depth(trimmed, limits.max_nesting_depth)?;
    let val: Value = serde_json::from_str(trimmed).map_err(|err| {
        Error::codec(
            "STREAM_FRAME_INVALID_JSON",
            format!("invalid JSONL stream frame JSON: {err}"),
        )
    })?;
    check_json_limits(&val, limits)?;
    serde_json::from_value(val).map_err(|err| {
        Error::validation(
            "INVALID_STREAM_FRAME",
            format!("JSONL line does not match StreamFrame schema: {err}"),
        )
    })
}

/// Returns `ErrorKind::StrictLosslessRefusal` code verification helper when converting built-in sessions.
#[allow(dead_code)]
fn _check_error_kind_exhaustive(kind: ErrorKind) -> u8 {
    kind.exit_code()
}
