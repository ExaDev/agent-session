//! Public Rust library facade for lossless cross-harness Agent Session conversion,
//! single-mode bidirectional delta sync, Draft 2020-12/`$dynamicRef` validation, pluggable secret
//! redaction, and embeddable read-only MCP recall.
//!
//! # Profiles
//!
//! - **Profile A (`default-features = false` / `portable`):** [`PortableEngine`] compiles strictly
//!   sans-I/O and `--target wasm32-unknown-unknown`-clean, linking only schema, core IR, mapper,
//!   and memory codecs without filesystem, SQLite, locking, or CLI/TUI dependencies.
//! - **Profile B (`native`, enabled by default):** [`Engine`] adds transactional storage adapters,
//!   multi-identity discovery, single-mode delta sync, crash-safe backup/rollback journals, and
//!   optional `watch` and `mcp-embed` capabilities.
//!
//! # Quick Start (Portable Sans-I/O)
//!
//! ```
//! use agent_session::{
//!     BuiltinHarness, ConvertOptions, HarnessName, PortableEngine, SchemaValidateOptions,
//!     SerializeFormat,
//! };
//!
//! let engine = PortableEngine::new();
//! let example = include_str!("../../../../examples/codex.agent-session.json");
//! let session = engine.parse_session(example)?;
//! engine.validate_session(&session, &SchemaValidateOptions::strict())?;
//!
//! let mut opts = ConvertOptions::new(HarnessName::Builtin(BuiltinHarness::ClaudeCode));
//! opts.dry_run = true;
//! let converted = engine.convert_session(&session, &opts)?;
//! assert!(!converted.canonical_session.entries.is_empty());
//!
//! let canonical_json = engine.serialize_session(&session, SerializeFormat::CanonicalRfc8785)?;
//! assert!(!canonical_json.is_empty());
//! # Ok::<(), agent_session::Error>(())
//! ```
//!
//! # Quick Start (Native In-Memory Ports)
//!
//! ```
//! # #[cfg(feature = "native")]
//! # fn main() -> Result<(), agent_session::Error> {
//! use agent_session::{
//!     BuiltinHarness, Engine, FixedClockPort, HarnessName, InMemoryLockBackupPort,
//!     InMemoryStoragePort, StaticIdentityPort,
//! };
//! use std::collections::BTreeMap;
//! use std::path::PathBuf;
//! use std::sync::Arc;
//!
//! let mem = InMemoryStoragePort::new();
//! let clock = Arc::new(FixedClockPort::new(1_765_880_000));
//! let lock_backup = Arc::new(InMemoryLockBackupPort::new(mem.clone(), clock.clone()));
//! let identity = Arc::new(StaticIdentityPort::default());
//! let mut roots = BTreeMap::new();
//! roots.insert(
//!     HarnessName::Builtin(BuiltinHarness::Codex),
//!     vec![PathBuf::from("/virt/codex")],
//! );
//!
//! let engine = Engine::builder()
//!     .state_root("/virt/state")
//!     .with_storage_port(Arc::new(mem))
//!     .with_lock_backup_port(lock_backup)
//!     .with_identity_port(identity)
//!     .with_clock_port(clock)
//!     .with_search_roots(roots)
//!     .build();
//!
//! let health = engine.diagnose_environment()?;
//! assert!(health.dirty_journals_clean);
//! # Ok(())
//! # }
//! # #[cfg(not(feature = "native"))]
//! # fn main() {}
//! ```

#![forbid(unsafe_code)]
#![deny(missing_docs)]

#[cfg(feature = "native")]
pub mod native;
pub mod portable;

pub use portable::{
    ConvertOptions, ConvertOutput, PortableEngine, PortableEngineBuilder, SerializeFormat,
    StreamFrameReader,
};

#[cfg(feature = "native")]
pub use native::{
    Engine, EngineBuilder, HarnessHealth, HealthReport, HealthStatus, NativeConvertOutcome,
};

// ── Curated Public Re-Exports Across Core Tier-1 Crates ───────────────────────

pub use agent_session_schema::{
    ActiveState, AgentSession, AnnotationEntry, ArtifactContent, ArtifactEncoding,
    AssistantMessageEntry, AsyncToolStatus, BranchSummaryEntry, BuiltinCanonicalTool,
    BuiltinDegradationCode, BuiltinHarness, CANONICAL_EXTENSION_SCHEMA_ID,
    CANONICAL_SESSION_SCHEMA_ID, CANONICAL_STREAM_SCHEMA_ID, CanonicalToolName, CheckpointEntry,
    CheckpointFileChange, CheckpointKind, CompactionEntry, CompactionTrigger, ContentBlock,
    ContextEditEntry, ContextEditOperation, CustomData, CustomEntry, DEFAULT_MAX_ARRAY_LENGTH,
    DEFAULT_MAX_DECOMPRESSED_BYTES, DEFAULT_MAX_FRAME_BYTES, DEFAULT_MAX_NESTING_DEPTH,
    DegradationCode, DegradationNotice, EntryBase, EntryOrigin, Error, ErrorKind, ExecutionStream,
    ExtensionDeclaration, ExtensionDeclarationMap, ExtensionHarnessName, ExtensionRegistry,
    ExternalArtifact, FidelityMode, FidelityReport, FileRefBlock, ForkLineage, GitInfo,
    HarnessExtensionManifest, HarnessName, HarnessStateMap, HeaderFrame, InterAgentMessageEntry,
    MediaBlock, MediaEncoding, ModelChangeEntry, ModelRef, NativeRowId, PermissionEventEntry,
    PermissionScope, PlanEntry, ProviderBinding, ProviderOpaqueBlock, ReasoningBlock,
    ResourceLimits, SPEC_VERSION, SchemaValidateOptions, SessionEntry, SessionMetadata,
    SessionOrigin, StreamFrame, StreamKind, StreamStatus, StructuredOutputValue,
    StructuredToolOutput, SyncCursor, SystemContextEntry, SystemContextMode, SystemEventEntry,
    TUNNEL_ENVELOPE_CUSTOM_TYPE, TextBlock, TextOrBlocks, TokenUsage, ToolCallBlock,
    ToolExecutionEntry, ToolExecutionStatus, ToolResultBlock, ToolSpec, TunnelDocumentPayload,
    TunnelEncoding, TunnelEnvelope, TunnelOriginsPayload, UsageEventEntry, UserMessageDelivery,
    UserMessageEntry, UserMessageSource, WaitKind, WorkspaceInfo, sha256_canonical_json,
    sha256_hex, to_canonical_json,
};

pub use agent_session_core::{
    ActiveBranchView, ConflictPolicy, DecodedStreamBatch, HandoffBundle, HandoffOptions,
    IncompleteTail, LeafDiff, LowerOptions, PeerSnapshot, ProjectionLedger, ProjectionRecord,
    RedactOptions, RedactionPatternBundle, RedactionRule, RedactionSummary, Redactor, SessionDiff,
    StreamDecoder, SyncAction, SyncPlan, ToolCallSummary, TranscriptQueryResult, TunnelPolicy,
    entry_content_fingerprint, pack_tunnel_envelope, unpack_tunnel_envelope,
};

pub use agent_session_mapper::{
    Base64Utf8Codec, CodecHook, CompiledCrosswalkSpec, DeclarativeMapper, PredicateFilter,
    Rfc3339NormalizeCodec, ToolAliasCodec,
};

pub use agent_session_codecs::{
    AgyBrainArtifact, AgyIndexedBlob, AgyNativeBundle, AgyStepRecord, ClaudeCodeNativeBundle,
    ClaudeSubagentTranscript, CodecDecodeOutput, CodecEncodeOutput, CodexNativeBundle,
    CodexSubagentRollout, KiloNativeBundle, NativeSessionPayload, PiNativeBundle, StrixMessageRow,
    StrixNativeBundle, T3CodeNativeBundle, all_builtin_primitive_tools,
    builtin_canonical_to_native, builtin_native_to_canonical, canonical_tool_to_native,
    native_tool_to_canonical,
};

// ── Curated Public Re-Exports Across Native Tier-2 / Surface Crates ───────────

#[cfg(feature = "native")]
pub use agent_session_store::{
    BackupRecord, BackupRequest, BackupRetentionPolicy, BackupTargetRecord, BackupTargetSpec,
    BackupVerification, ClockPort, DiscoveredSessionFile, ENV_AGENT_SHIM_HOME,
    ENV_AGENT_SHIM_IDENTITY_ID, ENV_CLAUDE_CODE_TASK_LIST_ID, ENV_CLAUDE_CONFIG_DIR, EnvSnapshot,
    FixedClockPort, IdentityPort, IdentityProfile, InMemoryLockBackupPort, InMemoryStoragePort,
    JournalState, LockBackupPort, LockGuard, OsIdentityPort, OsLockBackupPort, OsStoragePort,
    StaticIdentityPort, StoragePort, SystemClockPort,
};

#[cfg(feature = "native")]
pub use agent_session_adapters::{
    AdapterContext, AdapterRegistry, AdapterWriteOptions, AdapterWriteOutcome, AgyAdapter,
    ClaudeCodeAdapter, CodexAdapter, CustomAdapter, DiscoveredSession, HarnessAdapter, KiloAdapter,
    PiAdapter, StrixAdapter, T3CodeAdapter,
};

#[cfg(feature = "native")]
pub use agent_session_sync::{
    CancellationToken, HookSyncTrigger, PeerTarget, PersistentLedgerStore, SyncEvent, SyncOptions,
    SyncOrchestrator, SyncReport,
};

#[cfg(feature = "mcp-embed")]
pub use agent_session_mcp::{
    JSONRPC_INTERNAL_ERROR, JSONRPC_INVALID_PARAMS, JSONRPC_INVALID_REQUEST,
    JSONRPC_METHOD_NOT_FOUND, JSONRPC_PARSE_ERROR, JsonRpcError, JsonRpcResponse,
    MCP_PROTOCOL_VERSION, MCP_RESOURCE_NOT_FOUND, McpRouter, McpServerConfig, READ_ONLY_TOOL_NAMES,
    RESOURCE_TEMPLATE_SESSION, RESOURCE_URI_SESSIONS, serve_reader_writer, serve_stdio,
};

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    #[cfg(feature = "native")]
    use std::collections::BTreeMap;
    #[cfg(feature = "native")]
    use std::path::Path;

    const CODEX_EXAMPLE: &str = include_str!("../../../../examples/codex.agent-session.json");
    const CLAUDE_EXAMPLE: &str =
        include_str!("../../../../examples/claude-code.agent-session.json");
    const CORE_STREAM: &str =
        include_str!("../../../../examples/session-stream.agent-session.jsonl");
    const X_CURSOR_EXT: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session-ext.json");
    const X_CURSOR_SESSION: &str =
        include_str!("../../../../examples/extensions/x-cursor.agent-session.json");

    fn assert_send_sync_static<T: Send + Sync + 'static>() {}

    #[test]
    fn public_facade_satisfies_send_sync_static_bounds() {
        assert_send_sync_static::<PortableEngineBuilder>();
        assert_send_sync_static::<PortableEngine>();
        assert_send_sync_static::<StreamFrameReader>();
        assert_send_sync_static::<Error>();
        assert_send_sync_static::<ConvertOptions>();
        assert_send_sync_static::<ConvertOutput>();
        #[cfg(feature = "native")]
        {
            assert_send_sync_static::<EngineBuilder>();
            assert_send_sync_static::<Engine>();
            assert_send_sync_static::<HealthReport>();
            assert_send_sync_static::<NativeConvertOutcome>();
        }
        #[cfg(feature = "mcp-embed")]
        {
            assert_send_sync_static::<McpRouter>();
            assert_send_sync_static::<McpServerConfig>();
        }
    }

    #[test]
    fn portable_engine_covers_full_section_6_1_contract() {
        #[derive(Debug)]
        struct EchoCodec;
        impl CodecHook for EchoCodec {
            fn name(&self) -> &str {
                "echo_tag"
            }
            fn encode(
                &self,
                value: &Value,
                _params: Option<&Value>,
                _limits: &ResourceLimits,
            ) -> Result<Value, Error> {
                Ok(value.clone())
            }
            fn decode(
                &self,
                value: &Value,
                _params: Option<&Value>,
                _limits: &ResourceLimits,
            ) -> Result<Value, Error> {
                Ok(value.clone())
            }
        }

        let mut engine = PortableEngine::builder()
            .register_declarative_mapper(
                "local://facade-crosswalk",
                json!({
                    "source": "x-cursor-native",
                    "target": "agent-session-ir",
                    "rules": [{ "op": "move", "from": "a", "to": "b" }]
                }),
            )
            .unwrap()
            .register_custom_codec(EchoCodec)
            .register_redaction_rule(&RedactionRule {
                id: "custom.secret".to_owned(),
                description: "Custom test token".to_owned(),
                pattern: r"FACADE_SECRET_[A-Z0-9]+".to_owned(),
                replacement: "[REDACTED:CUSTOM]".to_owned(),
                target_fields: None,
            })
            .unwrap()
            .build();

        let composed = engine
            .compose_extension_registry(&[], &[("x-cursor", X_CURSOR_EXT, None)])
            .unwrap();
        assert!(composed.get_manifest("x-cursor").is_some());

        let manifest_val: Value = serde_json::from_str(X_CURSOR_EXT).unwrap();
        let mut parsed_manifest = engine.validate_manifest(&manifest_val).unwrap();
        parsed_manifest.declarative_mappings = None;
        engine
            .register_manifest(Some("x-cursor"), parsed_manifest)
            .unwrap();

        let mut session = engine.parse_session(CODEX_EXAMPLE).unwrap();
        engine
            .validate_session(&session, &SchemaValidateOptions::strict())
            .unwrap();

        let pretty = engine
            .serialize_session(&session, SerializeFormat::Pretty)
            .unwrap();
        let canonical = engine
            .serialize_session(&session, SerializeFormat::CanonicalRfc8785)
            .unwrap();
        assert!(pretty.len() > canonical.len());

        // StreamFrameReader + parse_stream_frame + materialize + compact.
        let mut reader = engine.stream_reader();
        let first_line = CORE_STREAM.lines().next().unwrap();
        let parsed_frame = engine.parse_stream_frame(first_line).unwrap();
        let _ = parsed_frame;
        let half = CORE_STREAM.len() / 2;
        let b1 = reader.push_chunk(&CORE_STREAM.as_bytes()[..half]).unwrap();
        let b2 = reader.push_chunk(&CORE_STREAM.as_bytes()[half..]).unwrap();
        let mut frames = b1.frames;
        frames.extend(b2.frames);
        let materialized = StreamFrameReader::materialize(&frames).unwrap();
        assert!(!materialized.entries.is_empty());
        let compacted = StreamFrameReader::compact(&frames, None).unwrap();
        assert!(compacted.len() <= frames.len());

        // Encode -> decode native bundle round-trip + convert_session (strict/redaction/dry_run).
        let encoded = engine
            .encode_native(
                &session,
                BuiltinHarness::Codex,
                &LowerOptions::new(HarnessName::Builtin(BuiltinHarness::Codex)),
            )
            .unwrap();
        let decoded = engine.decode_native(&encoded.native).unwrap();
        assert_eq!(decoded.session.entries.len(), session.entries.len());

        let mut opts = ConvertOptions::new(HarnessName::Builtin(BuiltinHarness::ClaudeCode));
        opts.dry_run = true;
        let mut red = RedactOptions::default();
        red.redact_secrets = true;
        red.strip_raw_origins = true;
        opts.redact_options = Some(red);
        session.session.title = Some("Contains FACADE_SECRET_XYZ123".to_owned());
        let converted = engine.convert_session(&session, &opts).unwrap();
        assert!(converted.dry_run);
        assert!(converted.payload.is_some());
        assert_eq!(
            converted.canonical_session.session.title.as_deref(),
            Some("Contains [REDACTED:CUSTOM]")
        );

        // Graph, query, diff, handoff, permission events, Trilean filter, and sync planning.
        assert!(!engine.list_streams(&session).is_empty());
        let branch = engine
            .traverse_active_branch(&session, None, true, true)
            .unwrap();
        assert!(!branch.entries.is_empty());
        let query = engine.query_transcript(&session, None).unwrap();
        assert!(query.user_request.is_some());
        let _perms = engine.extract_permission_events(&session);

        let filtered = engine
            .filter_entries(
                &session.entries,
                &json!({
                    "kind": "textCompare",
                    "op": "equals",
                    "left": { "kind": "reference", "key": "kind" },
                    "right": { "kind": "textLiteral", "value": "user_message" }
                }),
            )
            .unwrap();
        assert!(!filtered.is_empty());

        let claude = engine.parse_session(CLAUDE_EXAMPLE).unwrap();
        let diff = engine.diff_sessions(&session, &claude);
        assert!(!diff.identical);

        let handoff = engine
            .build_handoff(&session, &HandoffOptions::default())
            .unwrap();
        assert_eq!(handoff.session_id, session.session.id);

        let plan = engine
            .plan_delta_sync(
                &session,
                &[],
                &ProjectionLedger::new(),
                ConflictPolicy::ForkBranch,
            )
            .unwrap();
        assert!(plan.actions.is_empty());

        // Unregistered required extension refuses without override.
        let mut xcur: AgentSession = engine.parse_session(X_CURSOR_SESSION).unwrap();
        if let Some(exts) = xcur.extensions.as_mut()
            && let Some(decl) = exts.values_mut().next()
        {
            decl.required = Some(true);
        }
        let strict_engine = PortableEngine::new();
        let req_err = strict_engine
            .convert_session(
                &xcur,
                &ConvertOptions::new(HarnessName::Builtin(BuiltinHarness::Codex)),
            )
            .unwrap_err();
        assert_eq!(req_err.kind, ErrorKind::RequiredExtensionRefusal);
    }

    #[cfg(feature = "native")]
    #[test]
    fn native_engine_covers_discovery_doctor_sync_backups_custom_adapter_and_mcp() {
        use std::path::PathBuf;
        use std::sync::Arc;

        let mem = InMemoryStoragePort::new();
        let clock = Arc::new(FixedClockPort::new(1_765_880_000));
        let lock_backup = Arc::new(InMemoryLockBackupPort::new(mem.clone(), clock.clone()));
        let profile = IdentityProfile {
            id: "work".to_owned(),
            root_dir: PathBuf::from("/virt/.agent-shim/identities/work"),
            claude_config_dir: PathBuf::from("/virt/.claude"),
            claude_task_list_id: None,
            is_legacy: false,
        };
        let identity = Arc::new(StaticIdentityPort::new(
            Some(profile.clone()),
            vec![profile],
        ));
        let storage = Arc::new(mem);

        let codex_path = PathBuf::from("/virt/codex/2026/10/01/rollout-demo.jsonl");
        let claude_path = PathBuf::from("/virt/.claude/projects/demo/ses-demo.jsonl");
        let canonical_path = PathBuf::from("/virt/state/canonical.agent-session.json");

        let seed_codex = concat!(
            r#"{"timestamp":"2026-10-01T14:22:10Z","ordinal":0,"type":"session_meta","payload":{"session_id":"demo-1","cwd":"/virt/app","cli_version":"0.159.2"}}"#,
            "\n",
            r#"{"timestamp":"2026-10-01T14:22:12Z","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Run facade test"}]}}"#,
            "\n"
        );
        storage
            .write_atomic(&codex_path, seed_codex.as_bytes())
            .unwrap();

        let mut search_roots = BTreeMap::new();
        search_roots.insert(
            HarnessName::Builtin(BuiltinHarness::Codex),
            vec![PathBuf::from("/virt/codex")],
        );
        search_roots.insert(
            HarnessName::Builtin(BuiltinHarness::ClaudeCode),
            vec![PathBuf::from("/virt/.claude")],
        );

        let engine = Engine::builder()
            .state_root("/virt/state")
            .with_storage_port(storage.clone())
            .with_lock_backup_port(lock_backup.clone())
            .with_identity_port(identity)
            .with_clock_port(clock)
            .with_search_roots(search_roots)
            .build();

        // 1. Discover & diagnose healthy environment.
        let discovered = engine.discover_sessions(None).unwrap();
        assert_eq!(discovered.len(), 1);
        assert_eq!(
            discovered[0].harness,
            HarnessName::Builtin(BuiltinHarness::Codex)
        );

        let health = engine.diagnose_environment().unwrap();
        assert_eq!(health.status, HealthStatus::Healthy);
        assert!(health.dirty_journals_clean);
        assert!(health.claude_config_dir_immutable);

        // 2. Native conversion (dry_run vs actual write to Claude path).
        let mut dry_opts = ConvertOptions::new(HarnessName::Builtin(BuiltinHarness::ClaudeCode));
        dry_opts.dry_run = true;
        let dry_res = engine
            .convert_native_path(
                &HarnessName::Builtin(BuiltinHarness::Codex),
                &codex_path,
                Some(&claude_path),
                &dry_opts,
            )
            .unwrap();
        assert!(dry_res.dry_run);
        assert!(!storage.exists(&claude_path));

        // 3. Single-mode bidirectional delta sync (`sync_once`, `sync_hook_event`, `watch_sessions`).
        let peers = vec![
            PeerTarget::new(HarnessName::Builtin(BuiltinHarness::Codex), &codex_path),
            PeerTarget::new(
                HarnessName::Builtin(BuiltinHarness::ClaudeCode),
                &claude_path,
            ),
        ];
        let cancel = CancellationToken::new();
        let sync_report = engine
            .sync_once(
                Some(&canonical_path),
                None,
                &peers,
                &SyncOptions::default(),
                &cancel,
            )
            .unwrap();
        assert!(!sync_report.plan_noop);
        assert!(storage.exists(&claude_path));

        let hook_trigger =
            HookSyncTrigger::new("Stop", HarnessName::Builtin(BuiltinHarness::ClaudeCode));
        let hook_report = engine
            .sync_hook_event(Some(&canonical_path), None, &peers, &hook_trigger, &cancel)
            .unwrap();
        assert!(hook_report.plan_noop);

        #[cfg(feature = "watch")]
        {
            let mut events = Vec::new();
            let cycles = engine
                .watch_sessions(
                    Some(&canonical_path),
                    &peers,
                    &SyncOptions::default(),
                    std::time::Duration::from_millis(1),
                    Some(1),
                    &cancel,
                    |ev| events.push(ev),
                )
                .unwrap();
            assert_eq!(cycles, 1);
            assert!(!events.is_empty());
        }

        // 4. Standalone backup, verify, list, rollback, and prune (leaving dirty-journal clean).
        let bkp = engine
            .create_backup(
                &sync_report.session_id,
                Some(1),
                vec![BackupTargetSpec {
                    harness: "codex".to_owned(),
                    original_path: codex_path.clone(),
                }],
                true,
            )
            .unwrap();
        assert_eq!(bkp.state, JournalState::Committed);
        let ver = engine.verify_backup(&bkp.backup_id).unwrap();
        assert!(ver.intact);
        assert!(!engine.list_backups(None).unwrap().is_empty());
        let restored = engine.rollback_backup(&bkp.backup_id, false).unwrap();
        assert_eq!(restored.state, JournalState::RolledBack);
        let _pruned = engine.prune_backups().unwrap();

        // Simulate unfinalized snapshotted dirty journal -> diagnose_environment reports Unhealthy!
        let _dirty = lock_backup
            .create_backup(BackupRequest::new(
                &sync_report.session_id,
                Some(2),
                vec![BackupTargetSpec {
                    harness: "codex".to_owned(),
                    original_path: codex_path,
                }],
                false,
            ))
            .unwrap();
        let unhealthy = engine.diagnose_environment().unwrap();
        assert_eq!(unhealthy.status, HealthStatus::Unhealthy);
        assert!(!unhealthy.dirty_journals_clean);

        // 5. Embedded read-only MCP router inherits engine roots & ports cleanly.
        #[cfg(feature = "mcp-embed")]
        {
            let router = engine.mcp_router(None);
            let resp = router
                .handle_value(&json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": { "name": "session_list", "arguments": {} }
                }))
                .unwrap();
            let listed = resp.result.unwrap();
            assert_eq!(listed["isError"], false);
            assert!(listed["structuredContent"]["count"].as_u64().unwrap() >= 1);
        }

        // 6. CustomAdapter registration attaches custom harnesses cleanly onto Engine.
        struct DummyAdapter;
        impl CustomAdapter for DummyAdapter {
            fn harness(&self) -> HarnessName {
                HarnessName::parse("x-demo-ext").unwrap()
            }
            fn discover(
                &self,
                _roots: &[PathBuf],
                _ctx: &AdapterContext,
            ) -> Result<Vec<DiscoveredSession>, Error> {
                Ok(Vec::new())
            }
            fn read(
                &self,
                _target: &Path,
                _ctx: &AdapterContext,
            ) -> Result<CodecDecodeOutput, Error> {
                Err(Error::validation("UNIMPLEMENTED", "dummy"))
            }
            fn write(
                &self,
                _session: &AgentSession,
                _target: &Path,
                _opts: &AdapterWriteOptions,
                _ctx: &AdapterContext,
            ) -> Result<AdapterWriteOutcome, Error> {
                Err(Error::validation("UNIMPLEMENTED", "dummy"))
            }
        }
        let mut custom_engine = engine;
        custom_engine.register_custom_adapter(Arc::new(DummyAdapter));
        assert!(
            custom_engine
                .adapters()
                .get(&HarnessName::parse("x-demo-ext").unwrap())
                .is_some()
        );
    }
}
