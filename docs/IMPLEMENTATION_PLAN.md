# Agent Session Pure-Rust & Cross-Repository Implementation Plan

- **Document Status:** Canonical Implementation Plan & Dependency-Ordered DAG (v1.0.0)
- **Architecture Companion:** [`ARCHITECTURE.md`](ARCHITECTURE.md) (all architectural invariants, safety bounds, and schema contracts originate there)
- **Scope:** Pure-Rust programmatic library (`agent-session` facade crate + generated WASM SDK), CLI, TUI, and MCP server for `ExaDev/agent-session`; pure-Rust refactors of `ExaDev/trilean` & `ExaDev/crossmap`; downstream integrations across `Mearman/hookloom`, `ExaDev/agent-permissions`, `ExaDev/agent-comms`, & `ExaDev/agent-shim`; and public schema catalog registration in `SchemaStore/schemastore`

---

## 1. Implementation Strategy & Pure-Rust Governance

Every workspace crate under `ExaDev/agent-session`, `ExaDev/trilean`, and `ExaDev/crossmap` shares a unified engineering standard matching existing `ExaDev` Rust repositories (`rust/Cargo.toml`):

- **100% Pure Rust Core in `ExaDev/agent-session`:** Zero hand-authored TypeScript, JavaScript, or Python source files in `ExaDev/agent-session`. Any host glue (`.d.ts`/JS loaders for the WASM core) MUST be deterministically emitted by `wasm-bindgen` / `tsify` / Rust `xtask` directly from typed Rust definitions (following `ExaDev/trilean`'s `crates/wasm-npm` pattern).
- **Toolchain & Safety Profile:**
  - Rust **Edition 2024**, MSRV **`1.99.1`** (`[workspace.package] rust-version = "1.99.1"` in `Cargo.toml`, matching `ExaDev/trilean`).
  - `[workspace.lints.rust]`: `unsafe_code = "forbid"` on all library, codec, sync, CLI, TUI, and MCP crates (`deny` only at workspace level if `wasm-bindgen` FFI glue requires local allowance inside `bindings/agent-session-wasm`).
  - `[workspace.lints.clippy]`: `dbg_macro = "deny"`, `unwrap_used = "deny"`, `expect_used = "deny"`, `panic = "deny"`.
- **Programmatic Library API & SemVer Governance:**
  - Separate the publishable library facade crate (`agent-session`, enforcing `#![deny(missing_docs)]`) from the standalone binary crate (`agent-session-cli`) so library embedders never pull CLI (`clap`) or TUI (`ratatui`/`crossterm`) dependencies.
  - Mark extensible public enumerations and option builders `#[non_exhaustive]`; require `Send + Sync + 'static` across `Engine`, `PortableEngine`, and injectable port traits; forbid process-global mutable singletons; gate API compatibility in CI via `cargo semver-checks`.
  - Keep future foreign-language bindings (`UniFFI`, C-ABI, or `PyO3`) strictly additive in sibling binding crates wrapping the sans-I/O facade without altering core Rust APIs.
- **Cross-Runtime JSON Precision Parity:** Enable `serde_json` features `["float_roundtrip", "raw_value"]` everywhere so numeric bounds, canonical JSON (RFC 8785), and WASM-to-Node exchanges match ECMAScript `JSON.parse` / `JSON.stringify` bit-for-bit (mirroring `trilean` and `crossmap`).
- **Dual Target Split (Native Binary/Library + `wasm32` Core/SDK):** Pure sans-I/O crates and `agent-session` (`default-features = false`) MUST compile cleanly under `--target wasm32-unknown-unknown` with zero OS filesystem, process, network, `tokio`, or C-SQLite dependencies (`sqlite3` / `rusqlite` native C bindings stay strictly quarantined inside native I/O crates).

---

## 2. `ExaDev/agent-session` Cargo Workspace & Crate Blueprint

```
agent-session/
├── schema/                                # Authoritative Draft 2020-12 JSON Schemas (zero runtime code deps)
├── examples/                              # 8 core + session-stream + x-cursor extension suite
├── conformance/                           # Cross-harness round-trip & delta-sync JSON test corpus
├── docs/                                  # ARCHITECTURE.md & IMPLEMENTATION_PLAN.md
└── rust/
    ├── Cargo.toml / Cargo.lock / deny.toml
    ├── crates/                            # Pure library & binary crates (#![forbid(unsafe_code)])
    │   ├── agent-session-schema/          # Tier 1 (wasm32-clean): Schema types, RFC 8785, $dynamicRef + two-pass validator
    │   ├── agent-session-core/            # Tier 1 (wasm32-clean): Graph/DAG/stream IR, TunnelEnvelope, SyncCursor planner, redactor, queries
    │   ├── agent-session-mapper/          # Tier 1 (wasm32-clean): crossmap + trilean declarative mapper & HarnessExtensionManifest executor
    │   ├── agent-session-codecs/          # Tier 1 (wasm32-clean): Sans-I/O parsers/encoders for all 7 harnesses (bytes/rows -> IR)
    │   ├── agent-session-store/           # Tier 2 (native OS): Atomic rename, advisory locks, SQLite/WAL, zstd, backup/rollback, injectable port traits
    │   ├── agent-session-adapters/        # Tier 2 (native OS): Live 7-harness storage adapters + programmatic CustomAdapter registration
    │   ├── agent-session-sync/            # Tier 2 (native OS): Single-mode delta sync engine, hook fast-path, cancellation, observable watch events
    │   ├── agent-session/                 # Tier 2/3 Public Library Facade (`default-features = false` wasm32-clean; native/watch/mcp-embed)
    │   ├── agent-session-mcp/             # Tier 2/3 MCP Surface: Read-only stdio server + embeddable MCP router/handlers (`mcp-embed`)
    │   ├── agent-session-tui/             # Tier 3 (TUI surface): Interactive session browser, tree/DAG inspector, diff/sync confirmations
    │   └── agent-session-cli/             # Tier 3 (thin binary shell): `agent-session` CLI delegating to `agent-session` + `agent-session-tui`
    ├── bindings/
    │   └── agent-session-wasm/            # wasm-bindgen cdylib + tsify generated .d.ts & JS SDK package for hookloom/perms/shim/apps
    ├── tests/
    │   └── agent-session-conformance/     # Corpus runner verifying schema fidelity, library parity, round-trips, sync invariants, & WASM parity
    └── xtask/                             # Schema generation check, WASM SDK packaging, SemVer/release & SHA-pinning verification
```

### Detailed Crate Contracts

| Crate | Tier / `wasm32` | Core Dependencies | Key Responsibilities & Public Surface |
| :--- | :--- | :--- | :--- |
| **`agent-session-schema`** | Sans-I/O (Yes) | `serde`, `serde_json`, `jsonschema` (`default-features = false`, zero HTTP clients) | Strongly typed structs/enums for `AgentSession`, 16 `SessionEntry` variants, 7 `ContentBlock` types, `StreamFrame`, `HarnessExtensionManifest`, `ExtensionDeclarationMap`; strictly offline built-in Draft 2020-12 `$dynamicRef` + two-pass embedded schema validator covering all 7 anchors (`#extHarnessName`, `#extCanonicalToolName`, `#extDegradationCode`, `#extHarnessStateMap`, `#extCustomEntry`, `#extOpaqueBlock`, `#extStreamHarnessState`); enforces full `$id#/$defs/...` URI compliance. |
| **`agent-session-core`** | Sans-I/O (Yes) | `agent-session-schema`, `trilean-eval`, `sha2`, `flate2` (pure Rust `miniz_oxide`), `base64` | Tree/DAG normalization (`parent_id`/`logical_parent_id`), Claude `message.id` streaming deduplication, Codex dual-channel `codex_ui_mirror` folding, `IncompleteTail` partial-line watermark handling, 7-frame stream checkpoint rotation (`header`, `stream`, `entry`, `artifact`, `harness_state`, `cursor`, `tunnel_envelope`), `TunnelEnvelope` encode/decode with SHA-256 verification, `FidelityReport` lowering engine, `SyncCursor` pure delta-plan calculator, secret/path redactor (scrubbing tokens + `agent-comms` invite/passphrases), and cross-harness transcript queries (`userRequest`, `toolsThisTurn`, `latestToolCall`, `toolOutcomes`). |
| **`agent-session-mapper`** | Sans-I/O (Yes) | `agent-session-schema`, `crossmap`, `trilean-eval`, `trilean-json-shape` | Evaluates `HarnessExtensionManifest.declarative_mappings` via `crossmap`, translates `trilean` filter predicates for search/sync/redaction gates, binds bidirectional `ExtensionToolMapping` aliases, and enforces `extensions.*.required` policy. |
| **`agent-session-codecs`** | Sans-I/O (Yes) | `agent-session-core`, `agent-session-mapper`, `prost` + custom pure-Rust wire-level AST codec | Pure memory-to-IR and IR-to-memory codecs for Codex (`.jsonl` + `state_5` row structs), Claude Code (`jsonl` + `.meta.json` + task/team structs), Pi (`v1`/`v2`/`v3` + `custom`), AGY (`steps`/`summary` preserving unknown fields & omitted defaults verbatim via wire-level AST + `EntryOrigin.raw_protobuf_b64`/`AgyHarnessState.raw_summary_protobuf_b64` + `annotations/*.pbtxt`), T3 Code (CQRS row structs), Strix (`agent_messages` + `AgentCoordinator` JSON), Kilo (V1/V2 row structs), and `x-*` manifest extensions. |
| **`agent-session-store`** | Native OS (No) | `agent-session-schema`, `rusqlite` (bundled WAL), `zstd`, `fs2`/`fd-lock`, `notify` | Defines injectable `StoragePort`, `LockBackupPort`, `IdentityPort`, and `ClockPort` traits plus default OS implementations: exclusive advisory locking; atomic temp-file + `sync_all()` + rename writes; SQLite transaction helper; `.jsonl.zst` streaming bounded by `max_decompressed_bytes`; transactional pre-mutation backup/rollback journal (`pending` $\to$ `snapshotted` $\to$ `committed`/`rolled_back`); `agent-shim` identity root & symlink resolver respecting `CLAUDE_CONFIG_DIR` and `CLAUDE_CODE_TASK_LIST_ID`. |
| **`agent-session-adapters`** | Native OS (No) | `agent-session-codecs`, `agent-session-store` | Wires native discovery & storage I/O per harness alongside programmatic `CustomAdapter` trait registration: follows farm `projects` symlinks; skips `.superseded-*`/`.orphaned-*` as live Claude sessions; extracts AGY `brain/*.md`; reads/writes Strix `agents.db` + `.state/agents.json` + `approval-history/<hash>.jsonl` and Kilo V1/V2 SQLite + Git `snapshot/`. |
| **`agent-session-sync`** | Native OS (No) | `agent-session-adapters`, `agent-session-core` | Single-mode bidirectional delta sync orchestrator exposing programmatic `sync_once`, `sync_hook_event`, cooperative cancellation/deadline tokens, and observable `--watch` `SyncEvent` streams; active-writer lock avoidance, Strix `(row_count, first_row_id, first_row_hash)` destructive compaction epoch detection, concurrent `fork_branch` resolution, and automatic multi-target rollback on failure. |
| **`agent-session-mcp`** | Embeddable / Native OS (No) | `agent-session-core`, `agent-session-adapters`, `tokio` | Read-only-by-default MCP server and embeddable `McpRouter` / `McpHandlers` (`agent-session://sessions`, `agent-session://sessions/{id}`, `session_list`, `session_search`, `session_read`, `session_handoff`) applying strict secret redaction & keeping write tools disabled by default. |
| **`agent-session`** | Public Library Facade (`portable` yes / `native` optional) | `agent-session-schema`, `agent-session-core`, `agent-session-mapper`, `agent-session-codecs`; optional `agent-session-sync`, `agent-session-mcp` | Primary public Rust library crate (`crates.io` library entry; zero `clap`/`ratatui` deps): exposes ergonomic `PortableEngine`, `Engine`, `EngineBuilder`, `StreamFrameReader`, `ResourceLimits`, structured `Error`/`ErrorKind`, `#[non_exhaustive]` option structs, injectable ports (`StoragePort`, `LockBackupPort`, `IdentityPort`, `ClockPort`), `CustomAdapter`, and `CodecHook` under `#![deny(missing_docs)]` and `cargo semver-checks`. |
| **`agent-session-wasm`** | WASM FFI (Yes) | `agent-session` (`default-features = false`), `wasm-bindgen`, `tsify`, `js-sys` | Full programmatic WASM SDK compiled cleanly for Node 22+, Deno, Bun, browser, and edge runtimes: exports stateful `SessionRegistry` & `StreamDecoder` handles plus `validateSession`, `validateStreamFrame`, `validateManifest`, `decodeNativeTranscript`, `encodeNativeTranscript`, `convertSession`, `planDeltaSync`, `queryTranscript`, `extractPermissionEvents`, `filterEntries`, `diffSessions`, `buildHandoff`, and `redactSession`, with structured error envelopes (`code`, `message`, `path`, `recoverable`), memory guards (`MAX_NESTING_DEPTH = 500`, `MAX_ARRAY_LENGTH = 65_536`), and Rust-generated `.d.ts` bindings (zero hand-written JS/TS). |
| **`agent-session-tui`** | Native TUI (No) | `agent-session`, `ratatui`, `crossterm` | Four-view interactive TUI (session/identity browser with `trilean` filter bar, tree/DAG/stream explorer, fidelity/raw/tunnel inspector, dry-run mutation preview & confirmation) built exclusively over the `agent-session` library API. |
| **`agent-session-cli`** | Native CLI (No) | `agent-session` (`features = ["native", "watch", "mcp-embed"]`), `agent-session-tui`, `clap` | Thin standalone binary shell (`agent-session`) dispatching `convert`, `sync`, `validate`, `inspect`, `diff`, `doctor`, `backup`, `rollback`, `ext`, `tui`, and `mcp` with structured JSON output and exit codes `0`–`4`. |

### 2.1 Programmatic Library API Blueprint (Rust Crate & Generated WASM SDK)

- **Cargo Feature Matrix & Sync-by-Default Concurrency:**
  - `agent-session` (`default-features = false`, feature **`portable`**): Pure sans-I/O library (`wasm32`-clean; depends only on `agent-session-schema`, `agent-session-core`, `agent-session-mapper`, `agent-session-codecs`). Suited for Rust orchestrators in strict sandboxes, WASM plugins, and custom-storage hosts.
  - `agent-session` (default **`native`**): Adds `agent-session-store`, `agent-session-adapters`, and `agent-session-sync` (`sync_once`, `sync_hook_event`, discovery, backups, rollbacks). Both `portable` and `native` are strictly synchronous with **zero `tokio` async runtime requirement** so synchronous CLI hooks and host runtimes pay zero async overhead (async orchestrators invoke `Engine` cleanly via blocking pools).
  - `agent-session` + **`watch`** / **`mcp-embed`**: Enables filesystem watcher event streams (`Engine::watch_sessions`) and in-process `tokio`-backed read-only MCP routing (`McpRouter`) without spawning child processes.
  - `cargo add agent-session` links the library cleanly with zero CLI/TUI bloat; `cargo install agent-session-cli` installs the standalone binary.
- **Core Public Rust Surface (`agent-session` Crate):**
  - **Entries & Builders:** `PortableEngine::builder()` (offline `ExtensionRegistry`, `declarative_mappings`, custom `CodecHook`s, `ResourceLimits { max_nesting_depth: 500, max_array_length: 65_536, max_frame_bytes, max_decompressed_bytes }`) and `Engine::builder()` (adds native `StoragePort`, `LockBackupPort`, `IdentityPort`, `ClockPort` injection + `CustomAdapter` registration; zero global mutable singletons).
  - **Structured Options, Events & Errors (`#[non_exhaustive]`):** `ConvertOptions` (`dry_run`), `SyncOptions` (`dry_run`, cooperative `CancellationToken` / deadline budget), `RedactOptions`, `HandoffOptions`, `StreamFrameReader` (bounded-memory EOF-tolerant line reader emitting `StreamFrame` or `IncompleteTail`), `SyncEvent` (`Discovered`, `Deferred`, `CompactionEpochAdvanced`, `ConflictBranched`, `Committed`, `RolledBack`, `IncompleteTail`), `HealthReport`, and `Error { kind: ErrorKind, code, message, path, recoverable }` (`ValidationError`, `IoError`, `LockContentionDeferred`, `ConflictError`, `RequiredExtensionRefusal`, `StrictLosslessRefusal`, `IntegrityMismatchError`, `ResourceLimitExceeded`, `CodecError`).
  - **Ergonomic Methods:** `parse_session`, `parse_stream_frame`, `serialize_session`, `validate_session`, `validate_manifest`, `decode_native`, `encode_native`, `convert_session`, `plan_delta_sync`, `apply_sync_plan`, `sync_once`, `sync_hook_event`, `watch_sessions`, `query_transcript`, `extract_permission_events`, `filter_entries`, `diff_sessions`, `build_handoff`, `redact_session`, `discover_sessions`, `diagnose_environment`, `create_backup`, `verify_backup`, `rollback_backup`, and `list_backups`.
- **Generated WASM SDK (`packages/agent-session-wasm/`, Zero Hand-Written JS/TS):**
  - Rust `xtask` + `wasm-bindgen`/`tsify` emit strongly typed `.d.ts` definitions and dual ESM/CJS WASM loaders exposing:
    - Reusable in-memory instance handles **`SessionRegistry`** (stage offline extension manifests/crosswalks once cleanly per caller) and **`StreamDecoder`** (chunked incremental `.jsonl` frame decoder returning parsed frames plus byte-offset watermarks on `IncompleteTail`).
    - Pure stateless SDK functions mirroring Section 6.1 Profile A: `validateSession`, `validateStreamFrame`, `validateManifest`, `decodeNativeTranscript`, `encodeNativeTranscript`, `convertSession`, `planDeltaSync`, `queryTranscript`, `extractPermissionEvents`, `filterEntries`, `diffSessions`, `buildHandoff`, and `redactSession`.

---

## 3. Cross-Repository Implementation Plans

### 3.1 `ExaDev/trilean` (Pure-Rust Refactor + Predicate Extensions + Canonical Schema URL)

- **Pure-Rust Refactor:**
  - Eliminate hand-authored runtime logic in `packages/{trilean,trilean-regex,trilean-sql,trilean-linear}`: keep Rust crates (`trilean-eval`, `trilean-json-shape`, `trilean-regex`, `trilean-sql` if SQL guard moves into a workspace crate) as the sole runtime implementation.
  - Extend `crates/wasm-npm` + `rust/xtask` to generate the full npm package surface (`dist/`, generated `.d.ts`, thin generated WASM bootstrap) purely from Rust build outputs.
- **Predicate & Expression Extensions for `crossmap` / `agent-session`:**
  - Add glob/path matching operators (`pathMatches`, `startsWith`, `endsWith`), set/array quantifiers (`anyMatch`, `allMatch`) in `trilean-eval/src/tree.rs` so `crossmap` element gates and `agent-session` search/redaction/sync predicates evaluate without imperative JS callbacks.
  - Keep strict `MAX_NESTING_DEPTH = 500`, `MAX_ARRAY_LENGTH = 65_536`, `float_roundtrip`, and RFC 8785 canonical JSON emission.
- **Canonical Schema URL Standardization:**
  - Commit `schemas/trilean.schema.json` in `ExaDev/trilean` generated directly by `rust/xtask/src/schemas.rs`.
  - Change `published_schema()` `$id` from `https://cdn.jsdelivr.net/npm/trilean@{version}/schemas/trilean.schema.json` to **`https://raw.githubusercontent.com/ExaDev/trilean/main/schemas/trilean.schema.json`** across schema, docs, and conformance checks (keep release tags & npm tarball artifact uploads intact for consumers wanting tag pins).
  - Do **not** register `trilean.schema.json` as an auto-matched `fileMatch` entry in SchemaStore (it is an embeddable predicate grammar lacking root `"$schema"`).

### 3.2 `ExaDev/crossmap` (Pure-Rust Refactor + Engine Extensions + SchemaStore)

- **Pure-Rust Refactor:**
  - Refactor `bindings/crossmap-wasm/js/*.js` and `bindings/crossmap-py/python/crosswalk_codec/*.py` so zero mapping or validation logic stays in JS/Python: make `crates/crossmap` and `crates/crossmap-cli` (`default-features = false` pure core) authoritative, with `wasm-npm`/PyO3 emitting minimal generated bindings.
  - Upgrade `trilean` and `json-shape` dependencies in `rust/Cargo.toml` to the new pure-Rust `ExaDev/trilean` crates (`trilean-eval` + `trilean-json-shape`).
- **Format & Codec Extensions for `agent-session`:**
  - Extend `rust/crates/crossmap/src/{crosswalk.rs,executor.rs,ops/,validate.rs}` with:
    1. **Lossless Unmapped Residue Capture (`residue` / `keep_unmapped`):** Bidirectional capture of unmapped sibling properties into `EntryOrigin.extra_fields` and deterministic replay on inverse decode.
    2. **Tagged Union / Record Dispatch (`union` / `cases` gated by `trilean`):** Enables one crosswalk to dispatch heterogeneous `SessionEntry` (`kind`) and `ContentBlock` (`type`) records without brittle flat rules.
    3. **Recursive / Nested Tree & Array Transforms (`recurse` / nested wildcards):** Transforms nested `ExecutionStream`, sub-blocks inside `ToolResultBlock.content`, and tree parent/child remapping.
    4. **Custom Codec Registry Hooks (`codec` op / extensible formatters):** Allows host callers like `agent-session-mapper` to register deterministic reversible codecs (e.g. Base64-wire blobs, RFC 3339 timestamps, tool-name alias tables from `ExtensionToolMapping`).
- **Canonical Schema URL & SchemaStore Readiness:**
  - Update `rust/crates/crossmap/src/schema.rs` `schema_id()` to **`https://raw.githubusercontent.com/ExaDev/crossmap/main/schemas/crossmap.schema.json`** and `trilean_schema_id()` to **`https://raw.githubusercontent.com/ExaDev/trilean/main/schemas/trilean.schema.json`**.
  - Update `README.md`, `docs/format.md`, `docs/usage.md`, and `packages/crossmap/test/fixtures/consignment.crosswalk.json` (plus formalize `*.crosswalk.json` filename glob).
  - Verify SchemaStore `node ./cli.js check` Ajv resolution against the external `trilean.schema.json` `$ref`; if SchemaStore CI disallows cross-origin `$ref` lookup during schema validation, generate and commit an `xtask`-verified self-contained `schemas/crossmap.bundled.schema.json` (inlining `trilean` `$defs` via automated diff guard) and point `catalog.json` to that verified artifact during `N11`.

### 3.3 `Mearman/hookloom` (In-Process WASM SDK Integration + Lifecycle Sync + SchemaStore)

- **WASM SDK Integration:** Add dependency on the Rust-generated `agent-session-wasm` SDK npm package so `hookloom` calls pure sans-I/O `agent-session` logic synchronously/in-process in Node 22+ (reusing an instance-scoped `SessionRegistry` handle cleanly across multi-hook dispatches in daemon mode) without spawning subprocesses for transcript inspection.
- **Unify Both Claude-Only Transcript Readers:**
  - Replace hardcoded Claude JSONL parsing in [`src/examples/transcript.ts`](https://github.com/Mearman/hookloom/blob/main/src/examples/transcript.ts) (used by `src/examples/browser-close.ts`) **and** [`src/dispatch/repeat.ts`](https://github.com/Mearman/hookloom/blob/main/src/dispatch/repeat.ts) (`latestToolCall` for `dropStalledStop`) with calls into the `agent-session-wasm` SDK (`decodeNativeTranscript` + `queryTranscript`), enabling cross-harness hook evaluation across `claude`, `codex`, and `antigravity`.
- **Canonical `session.id` State Keying & `x-hookloom` Extension:**
  - Upgrade `src/dispatch/state.ts::sessionKey` so when a canonical Agent Session cursor index binds `(harness, native_session_id)` $\to$ canonical `session.id`, `repeat`, `pressure` (`src/examples/pressure.ts`), and `dropStalledStop` records persist across harness switches under canonical session identity.
  - Define and validate `x-hookloom.agent-session-ext.json` (`CustomEntry` `custom_type: "x-hookloom.event.v1"`, `harness_state["x-hookloom"]`).
- **Lifecycle Delta Sync Triggers Respecting Harness Timing Contracts:**
  - Ship a built-in example hook (`src/examples/agent-session-sync.ts`) attaching to `Stop`, `PostCompact`, `SubagentStop`, `PostInvocation`, and `SessionStart`.
  - Use `async: true` on Claude Code/Codex where supported; for `SessionEnd` (`1.5s` Claude cap / `3s` Codex shutdown cap in `src/events.ts`) and Antigravity (`synchronous only`, 30s default, strict camelCase protojson exit `0`), enqueue a fire-and-forget detached `agent-session sync --hook-event` child (`detached: true`, `stdio: 'ignore'`, unref'd handle under a strict `<50ms` dispatch budget) and return `{}` immediately without blocking tight shutdown windows.
- **Canonical Schema URL & SchemaStore:** Update `scripts/write-schema.ts` to emit `$id: https://raw.githubusercontent.com/Mearman/hookloom/main/schemas/registry.schema.json`, commit `schemas/registry.schema.json` (verifying byte-equality in CI), update `README.md` (removing `unpkg.com`), and register `**/hookloom/registry.json` in SchemaStore.

### 3.4 `ExaDev/agent-permissions` (Schema URL Alignment + Multi-Harness Replay via WASM SDK)

- **Canonical Schema URL & SchemaStore Migration:**
  - Keep existing `$id` (`https://raw.githubusercontent.com/ExaDev/agent-permissions/main/agent-permissions.schema.json`) in `tsdown.config.ts`, update `README.md` (currently using `releases/latest/download/...`), `.agents/permissions.json`, `spec/examples/*.json`, and `src/test/schema-artifact.test.ts` to reference the single raw GitHub URL (preserving release-asset uploads for tag-pinned consumers).
  - Fix stale `SchemaStore` `catalog.json` entry #1576 (`Mearman/agent-permissions` $\to$ `ExaDev/agent-permissions`).
- **Taxonomy & Cross-Harness Replay Alignment:**
  - Align `PermissionBehavior` (`allow`/`ask`/`deny`), `PermissionMode`, and `CanonicalToolName` tables between `src/compat/enums.ts` and `agent-session`'s `PermissionEventEntry` (`allow`, `action`, `scope`, `rule_source`, `user_deny_instruction`, plus `EntryBase.annotations` for prompt/ask nuance), mode-transition metadata, and `CanonicalToolName`.
  - Upgrade `src/replay.ts` (`parseTranscript`, `replayCalls`, `suggestRules`) to consume the `agent-session-wasm` SDK (`extractPermissionEvents`) alongside pure-Rust `trilean` WASM (`PredicateNodeSchema`), replacing fragile English string matching on Claude `tool_result` errors with normalized `PermissionEventEntry` + `ToolExecutionEntry` outcomes across all 7 harnesses.

### 3.5 `ExaDev/agent-comms` (Mesh Envelope Alignment + Handoff Pointers + Secret Scrubbing Contract)

- **Extension & Envelope Contract:** Define `x-agent-comms.agent-session-ext.json` binding `agent-comms` `RoomMessage`, `DmMessage`, `DeliveryEvent` (`Direct` / `Relayed` / `Queued` delivery statuses across `SentRoomMessage` / `SentDm`), peer certificate fingerprint / SEC1 `deviceId`, and petnames cleanly onto `InterAgentMessageEntry` (`kind: "inter_agent_message"`), provenance `EntryOrigin.extra_fields` / `annotations`, and `harness_state["x-agent-comms"]`.
- **Canonical Session Handoff Pointers:** Extend `IdentitySlot` (`src/core/identity-store.ts`) and peer/DM metadata envelopes with optional `agent_session_id` and `stream_id` fields so agents collaborating over the mesh can exchange canonical session pointers and pull context through `agent-session`'s read-only `session_handoff` MCP tool without flooding mesh frames.
- **Secret Isolation Guarantee:** Publish machine-readable regex/token patterns for `agent-comms` connection codes, account invite strings, and passphrase markers so `agent-session-core`'s redactor scrubs any leaked mesh credentials before MCP/share output.

### 3.6 `ExaDev/agent-shim` (Multi-Identity Contract + Canonical Schema URLs + Shared Pure Core)

- **Canonical Schema URLs & SchemaStore:** Update `rust/crates/agent-shim-core/src/config_schemas.rs` schema `$id` prefix from `https://github.com/ExaDev/agent-shim/schema/...` to **`https://raw.githubusercontent.com/ExaDev/agent-shim/main/schema/<Name>.schema.json`** across all 22 exported schema definitions (starting with `PortableConfig.schema.json`, `GlobalConfig.schema.json`, and `Identity.schema.json`), preserving CI's `git diff --exit-code schema/` freshness check and registering unambiguous config globs in SchemaStore.
- **Identity & Transcript Contract Sharing:**
  - Guarantee Keychain path immutability (`~/.agent-shim/identities/<id>`, `~/.claude-use`) and farm symlink discovery rules in `agent-session-store`.
  - Expose optional `AGENT_SHIM_IDENTITY_ID`, `CLAUDE_CONFIG_DIR`, and `CLAUDE_CODE_TASK_LIST_ID` hints cleanly to `agent-session-adapters`.
  - Refactor duplicated Claude transcript parsing (`agent-shim-core` & `src/agents/read.ts`) to depend programmatically on `agent-session` (`default-features = false`, or directly `agent-session-core` / `agent-session-codecs`) and the `agent-session-wasm` SDK where Node hosts run, keeping `bridge-session` (`cse_` Remote Control join) extensions cleanly layered on top.

### 3.7 `SchemaStore/schemastore` (via `Mearman/schemastore` Fork)

All SchemaStore updates execute strictly **after** upstream repositories merge their standardized raw schema URLs to `main` (so SchemaStore's live URL fetch & coverage checks succeed):

| Alphabetical Entry Name | Upstream URL (`raw.githubusercontent.com/.../main/...`) | Specific `fileMatch` Globs | Action |
| :--- | :--- | :--- | :--- |
| **`Agent Permission Policy`** | `https://raw.githubusercontent.com/ExaDev/agent-permissions/main/agent-permissions.schema.json` | `["**/.agents/permissions.json", "**/.agents/permissions.local.json"]` | **Update** existing entry (`Mearman` $\to$ `ExaDev`) |
| **`Agent Session`** | `https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session.schema.json` | `["*.agent-session.json"]` | **Add** in alphabetical order |
| **`Agent Session Extension Manifest`** | `https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-extension.schema.json` | `["*.agent-session-ext.json"]` | **Add** in alphabetical order |
| **`agent-shim Configuration`** | `https://raw.githubusercontent.com/ExaDev/agent-shim/main/schema/PortableConfig.schema.json` | `["**/.agent-shim.json", "**/.agent-shim.local.json", "**/.claude-use.json", "**/.claude-use.local.json"]` | **Add** in alphabetical order (optionally paired with `GlobalConfig.schema.json` at `**/.agent-shim/config.json` and `Identity.schema.json` at `**/.agent-shim/identities/*/identity.json`) |
| **`Crossmap Crosswalk`** | `https://raw.githubusercontent.com/ExaDev/crossmap/main/schemas/crossmap.schema.json` | `["*.crosswalk.json", "*.crossmap.json"]` | **Add** in alphabetical order (verify chained `trilean` `$ref`) |
| **`hookloom Registry`** | `https://raw.githubusercontent.com/Mearman/hookloom/main/schemas/registry.schema.json` | `["**/hookloom/registry.json"]` | **Add** in alphabetical order |

*Excluded from `catalog.json` auto-matching:* `trilean.schema.json` (`https://raw.githubusercontent.com/ExaDev/trilean/main/schemas/trilean.schema.json` — embeddable library sub-schema lacking standalone root `"$schema"`) and `agent-session-stream.schema.json` (`https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-stream.schema.json` — multi-record JSONL stream schema incompatible with single-object JSON IDE validators).

Validation workflow required in `Mearman/schemastore` (with matching positive/negative test fixtures under `src/test/<schema-slug>/` where required for coverage):
1. `npm run prettier`
2. `npm run typecheck`
3. `npm run eslint`
4. `node ./cli.js check`
5. `node ./cli.js coverage`
6. Open PR from feature branch on `Mearman/schemastore` $\to$ `SchemaStore/schemastore` and verify CI green on both upstream repos and SchemaStore.

---

## 4. Dependency-Ordered Implementation DAG

### 4.1 Visual Implementation DAG

```mermaid
flowchart TD
    N01["N01: agent-session Schemas on main"]
    N02["N02: trilean Pure-Rust + Raw Schema"]
    N03["N03: agent-shim Identity + Raw Schemas"]

    N04["N04: crossmap Pure-Rust + Extensions + Raw Schema"]
    N05["N05: agent-session Schema and IR Core Crates"]
    N06["N06: agent-permissions Taxonomy + Raw URL"]
    N07["N07: agent-comms Envelopes + x-agent-comms"]
    N08["N08: hookloom Registry Schema + x-hookloom"]

    N09["N09: agent-session Mapper Crate"]
    N10["N10: agent-session Store, Injectable Ports, Backups"]
    N11["N11: SchemaStore Fork PR and CI Checks"]

    N12["N12: Sans-I/O Codecs: Codex, Claude, Pi"]
    N13["N13: Sans-I/O Codecs: AGY, T3, Strix, Kilo"]

    N14["N14: Native Adapters: Codex, Claude, Pi"]
    N15["N15: Native Adapters: AGY, T3, Strix, Kilo"]
    N16["N16: agent-session-wasm Programmatic WASM SDK"]

    N17["N17: agent-session-sync Delta Orchestrator"]
    N18["N18: agent-session-mcp Stdio + Embeddable Server"]
    N19["N19: agent-permissions WASM Replay Upgrade"]
    N20["N20: agent-shim Core/WASM Codec Adoption"]

    N21["N21: agent-session Public Rust Facade Library Crate"]
    N22["N22: agent-session-tui Surface"]
    N23["N23: agent-comms Handoff Pointers + Replay"]

    N24["N24: agent-session-cli Thin Unified Binary Shell"]

    N25["N25: hookloom WASM Transcript + Sync Hooks"]

    N26["N26: Cross-Repo E2E Conformance, SDK and Fault Tests"]
    N27["N27: Pure-Rust Crates, SDK, Binaries, Final CI"]

    N01 --> N05
    N01 --> N06
    N01 --> N07
    N01 --> N08
    N01 --> N11

    N02 --> N04
    N02 --> N19

    N03 --> N10
    N03 --> N11
    N03 --> N20

    N04 --> N09
    N04 --> N11

    N05 --> N09
    N05 --> N10
    N05 --> N16

    N06 --> N11
    N06 --> N19

    N07 --> N23

    N08 --> N11
    N08 --> N25

    N09 --> N12
    N09 --> N13
    N09 --> N16

    N10 --> N14
    N10 --> N15

    N11 --> N27

    N12 --> N14
    N12 --> N16
    N12 --> N20

    N13 --> N15
    N13 --> N16

    N14 --> N17
    N14 --> N18
    N15 --> N17
    N15 --> N18

    N16 --> N19
    N16 --> N20
    N16 --> N23
    N16 --> N25

    N17 --> N21
    N17 --> N22

    N18 --> N21
    N18 --> N23

    N19 --> N26
    N20 --> N26

    N21 --> N24
    N21 --> N26

    N22 --> N24
    N22 --> N26

    N23 --> N26

    N24 --> N25
    N24 --> N26

    N25 --> N26

    N26 --> N27
```

### 4.2 Authoritative Tabular Implementation DAG

| ID | Wave | Repo | Deliverable | Depends On | Key Contract / Output | Verification Gate |
| :--- | :---: | :--- | :--- | :--- | :--- | :--- |
| `N01` | 0 | `ExaDev/agent-session` | Publish v1.0.0 core, stream, extension schemas and `x-cursor` suite on `main` | `none` | Authoritative Draft 2020-12 schemas (`spec_version: "1.0.0"`) | `check_schema`, 16 entries, 7 blocks, 32 negative cases pass |
| `N02` | 0 | `ExaDev/trilean` | Pure-Rust refactor, WASM pkg gen, glob/array predicate ops, `schemas/trilean.schema.json` raw URL | `none` | `trilean-eval`, `trilean-json-shape`, raw `$id`, tag pin | `cargo test`, conformance corpus, `git diff --exit-code schemas/` |
| `N03` | 0 | `ExaDev/agent-shim` | Multi-identity/symlink env contract + raw GitHub schema `$id` across 22 schemas | `none` | `CLAUDE_CONFIG_DIR`/`AGENT_SHIM_ROOT` contract; raw `$id`s | `cargo test`, schema diff guard, CI green on `main` |
| `N04` | 1 | `ExaDev/crossmap` | Pure-Rust refactor, WASM/Py gen, residue/union/tree/codec ops, raw schema URL + `trilean` `$ref` | `N02` | Extended `crossmap` crate + `schemas/crossmap.schema.json` | `cargo test`, property round-trip & conformance corpus green |
| `N05` | 1 | `ExaDev/agent-session` | `agent-session-schema` and `agent-session-core` sans-I/O crates | `N01` | IR types, `$dynamicRef` + 2-pass validator, `TunnelEnvelope`, `SyncCursor` planner, redactor | `cargo test --target wasm32-unknown-unknown` & native unit/prop tests |
| `N06` | 1 | `ExaDev/agent-permissions` | Raw URL alignment in README/docs/tests + `CanonicalToolName`/`PermissionEventEntry` map | `N01` | Consistent raw URL + canonical permission mapping table | `pnpm run check`, `pnpm run pkgcheck` green on `main` |
| `N07` | 1 | `ExaDev/agent-comms` | `x-agent-comms` extension manifest + `InterAgentMessageEntry` & secret-scrub patterns | `N01` | `x-agent-comms.agent-session-ext.json`, handoff envelope spec | `x-agent-comms` validated against `agent-session-extension.schema.json` |
| `N08` | 1 | `Mearman/hookloom` | Committed `schemas/registry.schema.json` (raw `$id`), `x-hookloom` extension manifest | `N01` | `schemas/registry.schema.json`, `x-hookloom.agent-session-ext.json` | `pnpm typecheck && pnpm lint:check && pnpm test` green on `main` |
| `N09` | 2 | `ExaDev/agent-session` | `agent-session-mapper` crate wiring `crossmap` + `trilean` + extension manifests | `N04`, `N05` | `HarnessExtensionManifest.declarative_mappings` & `trilean` filter eval | Bidirectional `x-cursor` crosswalk & predicate unit/conformance tests |
| `N10` | 2 | `ExaDev/agent-session` | `agent-session-store` native crate (atomic I/O, locks, SQLite/WAL, backup/rollback, injectable port traits) | `N03`, `N05` | `StoragePort`, `LockBackupPort`, `IdentityPort`, `ClockPort`, `max_decompressed_bytes` | Crash/rollback fault-injection & symlink preservation tests |
| `N11` | 2 | `SchemaStore/schemastore` | Fork PR updating `Agent Permission Policy` & adding `Agent Session`, ext, `Crossmap`, `hookloom`, `agent-shim` | `N01`, `N03`, `N04`, `N06`, `N08` | Alphabetical `src/api/json/catalog.json` entries & fixtures | `prettier`, `typecheck`, `eslint`, `node ./cli.js check`, `node ./cli.js coverage` |
| `N12` | 3 | `ExaDev/agent-session` | `agent-session-codecs` sans-I/O JSONL/tree/DAG codecs (Codex, Claude Code, Pi) | `N09` | Pure memory codecs + Claude fragment dedupe & Codex `codex_ui_mirror` | Byte-exact fixture round-trips & `wasm32` build check |
| `N13` | 3 | `ExaDev/agent-session` | `agent-session-codecs` sans-I/O DB-row & Protobuf wire-level AST codecs (AGY, T3 Code, Strix, Kilo) | `N09` | Pure codecs preserving raw wire bytes (omitted defaults & unknown fields) & V1/V2 rows | Byte-exact fixture round-trips & `wasm32` build check |
| `N14` | 4 | `ExaDev/agent-session` | `agent-session-adapters` native adapters + `CustomAdapter` support (Codex `.jsonl.zst`, Claude, Pi) | `N10`, `N12` | Live discovery + read/write adapters on OS files | Real fixture tree round-trip + `.superseded-`/`.orphaned-` exclusion tests |
| `N15` | 4 | `ExaDev/agent-session` | `agent-session-adapters` native adapters + `CustomAdapter` support (AGY, T3, Strix, Kilo) | `N10`, `N13` | Transactional DB + sidecar read/write adapters | SQLite WAL + coordinator snapshot + destructive-reset simulation tests |
| `N16` | 4 | `ExaDev/agent-session` | `agent-session-wasm` full programmatic WASM SDK + Rust-generated `.d.ts`/ESM/CJS npm package | `N05`, `N09`, `N12`, `N13` | `SessionRegistry`, `StreamDecoder`, stateless SDK functions, typed error envelopes, generated `.d.ts` | `wasm32-unknown-unknown` build, zero native-I/O deps, `.d.ts` typecheck & Node smoke tests |
| `N17` | 5 | `ExaDev/agent-session` | `agent-session-sync` bidirectional delta sync orchestrator, hook fast-path, cancellation, `SyncEvent` watch stream | `N14`, `N15` | Echo-free `SyncCursor` engine, Strix epoch reset, conflict branching | Multi-harness property tests ($A \leftrightarrow B \leftrightarrow C$ idempotence & zero echo) |
| `N18` | 5 | `ExaDev/agent-session` | `agent-session-mcp` read-only-by-default stdio server & embeddable `McpRouter` crate | `N14`, `N15` | `session_list`, `session_search`, `session_read`, `session_handoff`, `McpRouter` | Stdio JSON-RPC + in-process `McpRouter` tests + redaction enforcement |
| `N19` | 5 | `ExaDev/agent-permissions` | Upgrade `src/replay.ts` to consume `agent-session-wasm` SDK + pure-Rust `trilean` WASM across all 7 harnesses | `N02`, `N06`, `N16` | Normalized `PermissionEventEntry` / `ToolExecutionEntry` replay | Multi-harness policy replay + rule suggestion conformance tests |
| `N20` | 5 | `ExaDev/agent-shim` | Replace duplicated Claude transcript parser with `agent-session` (`default-features = false`)/`codecs`/WASM SDK | `N03`, `N12`, `N16` | Single-source transcript & agent-tree reading preserving `bridge-session` | `agent-shim` Rust + conformance test suite parity checks |
| `N21` | 6 | `ExaDev/agent-session` | `agent-session` public Rust facade library crate (`portable`/`native`/`watch`/`mcp-embed`), builders, `#[non_exhaustive]` SemVer API | `N17`, `N18` | `PortableEngine`, `Engine`, `StreamFrameReader`, injectable ports, `#![deny(missing_docs)]` | `cargo test --no-default-features`, `--target wasm32-unknown-unknown`, `--doc`, `cargo semver-checks` |
| `N22` | 6 | `ExaDev/agent-session` | `agent-session-tui` interactive browser, tree/DAG viewer, fidelity drawer, guided confirm | `N17` | 4-view TUI with background indexing & safe mutation modals | Deterministic frame-buffer snapshot tests |
| `N23` | 6 | `ExaDev/agent-comms` | Record `InterAgentMessageEntry` streams + exchange canonical `agent_session_id` handoffs | `N07`, `N16`, `N18` | Peer presence session IDs, room/DM stream recording, MCP/SDK handoff recall | Mesh integration tests + redaction verification (no invite leaks) |
| `N24` | 7 | `ExaDev/agent-session` | `agent-session-cli` thin unified binary shell delegating to `agent-session` + `agent-session-tui` | `N21`, `N22` | `agent-session` CLI exit codes `0`–`4`, `--strict`, `--redact` | Integration tests covering every verb, dry-run, and exit code |
| `N25` | 8 | `Mearman/hookloom` | Integrate `agent-session-wasm` SDK in `transcript.ts` & `repeat.ts`, detached sync hooks, `x-hookloom` state | `N08`, `N16`, `N24` | Cross-harness hooks + canonical `session.id` repeat/pressure memory | `pnpm test && pnpm test:e2e` across Claude, Codex, Antigravity mocks |
| `N26` | 9 | `ExaDev/agent-session` | Full cross-repo E2E suite: round-trip, Rust facade & WASM SDK parity, custom-port injection, rollback, SchemaStore fixtures | `N19`, `N20`, `N21`, `N22`, `N23`, `N24`, `N25` | Unified conformance report across 7 harnesses, library APIs & 7 sibling repos | 100% pass across Rust facade, WASM-in-Node/ESM/CJS, CLI/TUI/MCP, and sibling suites |
| `N27` | 10 | `ExaDev/agent-session` | Pure-Rust release automation (`agent-session` + crates on `crates.io` & `docs.rs`, `agent-session-cli` bins/Homebrew/Scoop, WASM npm SDK, tag pins, CI green) | `N11`, `N26` | Tagged v1.0.0 crates, bins, WASM SDK, SHA-pinned CI workflows, SchemaStore PR green | All upstream CI + SchemaStore CI green; clean install & `cargo add` smoke checks |

### 4.3 Cross-Repo Contract Freeze Points

| Freeze Point | Unlocking Nodes | Locked Artifact / Contract | Parallel Downstream Waves Unlocked |
| :--- | :--- | :--- | :--- |
| **Freeze F1 (Schema & Identity Baseline)** | `N01`, `N02`, `N03` | Core/Stream/Extension Draft 2020-12 schemas; `trilean` canonical grammar & raw URL; `agent-shim` identity/symlink/env contract | `N04` (`crossmap`), `N05` (`agent-session-core`), `N06`–`N08` (`agent-permissions`, `agent-comms`, `hookloom` extensions & URLs), `N10` (`agent-session-store`) |
| **Freeze F2 (Declarative Mapper & Catalog)** | `N04`, `N05`, `N06`, `N08`, `N09` | Extended `crossmap` pure-Rust API + SchemaStore-eligible raw URLs across all repos | `N11` (SchemaStore fork PR), `N12` & `N13` (parallel sans-I/O codec development for all 7 harnesses) |
| **Freeze F3 (Adapters & Portable WASM SDK ABI)** | `N14`, `N15`, `N16` | Frozen memory-only `wasm-bindgen`/`tsify` SDK ABI & native adapter port traits | Wave 5 parallelism (`N17` sync, `N18` read-only/embeddable MCP, `N19` `agent-permissions`, `N20` `agent-shim`), followed cleanly by Wave 6 (`N21` facade, `N22` TUI, `N23` `agent-comms`) |
| **Freeze F4 (Public Rust Facade Library & SemVer Contract)** | `N21` | `#[non_exhaustive]` Rust API (`Engine`, `PortableEngine`, `StreamFrameReader`, injectable ports, feature matrix) verified by `cargo semver-checks` | Thin CLI binary (`N24`) in Wave 7, `hookloom` integration (`N25`) in Wave 8, and third-party Rust orchestrator adoption without TUI/CLI coupling |

### 4.4 Critical Path Analysis

Computing the longest path across `N01`–`N27`:

- **12 Symmetric Critical Paths (10 hops / 11 Waves 0–10):**
  $$\text{\{N01 → N05, N02 → N04\}} \to \text{N09} \to \text{\{N12 → N14, N13 → N15\}} \to \text{\{N17 → N21, N18 → N21, N17 → N22\}} \to \text{N24} \to \text{N25} \to \text{N26} \to \text{N27}$$
  *(Exact length: 11 sequential nodes per path — two Wave 0–1 origins × two Wave 3–4 codec/adapter tracks × three Wave 5–6 tracks converging through `N24` (thin CLI binary shell) $\to$ `N25` (`hookloom`) $\to$ `N26` $\to$ `N27`)*
- **Structural Optimization Enabled by Separating Facade (`N21`), Sans-I/O WASM SDK (`N16`), and Adapters (`N14`/`N15`):**
  - Adding the public `agent-session` Rust facade library (`N21`) in **Wave 6** runs concurrently with `agent-session-tui` (`N22`) and `agent-comms` (`N23`), adding **zero hops** to the critical path while strictly isolating library consumers (`portable` / `native`) from `clap` and `ratatui`.
  - Meanwhile, `N16` (`agent-session-wasm`) depends ONLY on sans-I/O nodes (`N05`, `N09`, `N12`, `N13`) with **zero transitive dependency** on `N10`, `N14`, `N15`, `N17`, `N18`, or `N21`, unblocking `agent-permissions` (`N19`) and `agent-shim` (`N20`) in **Wave 5** and `agent-comms` (`N23`) in **Wave 6**!

---

## 5. Testing, Conformance, CI/CD & Release Strategy

1. **Cross-Language Conformance Corpus (`tests/agent-session-conformance`):**
   - Pure JSON fixtures exercised identically by native Rust (`agent-session`) tests and the `agent-session-wasm` SDK running inside Node 22:
     - $H \to \text{IR} \to H$ byte-exact round-trip fixtures across all 7 canonical built-in harness IDs (`codex`, `claude-code`, `agy`, `pi`, `t3code`, `strix`, `kilo`) — covering Codex `.jsonl.zst` & `last_token_usage`, Claude Code streaming fragment dedupe & `CLAUDE_CODE_TASK_LIST_ID`, AGY wire-level omitted defaults & `GENERIC`-to-`tool_calls` correlation, Pi `v1`/`v2`/`v3` & `context_edit`, T3 Code CQRS rows & `_provider_threads` deduplication, Strix coordinator snapshots, and Kilo V1/V2 dual-writes.
     - Extensibility suite verifying all 7 `$dynamicAnchor` hooks, `IncompleteTail` partial EOF trailing lines, offline-only extension resolution (hard-failing any implicit network attempt or SHA-256 digest mismatch), and full `$id#/$defs/...` URI resolution.
     - $A \to \text{Hub} \to A$ `agent-session.envelope.v1` tunneling suite.
     - Property-based delta-sync invariants ($A \leftrightarrow B \leftrightarrow C$ commutativity, zero echo, Strix destructive compaction reset recovery, and 7-frame JSONL stream log rotation).
2. **Programmatic Library & SDK Verification Gate:**
   - **Cargo Feature Matrix:** Verify compilation and unit tests across `--no-default-features` (`portable`), `--no-default-features --target wasm32-unknown-unknown`, default `native`, and `--all-features` (`watch`, `mcp-embed`), confirming zero `clap`/`ratatui`/`crossterm` leakage into the `agent-session` library graph.
   - **API Stability & Documentation Tests:** Run `cargo test --doc` over all public crate rustdoc examples and gate PRs with `cargo semver-checks` alongside `#![deny(missing_docs)]`.
   - **Deterministic Port Injection & Streaming Bounds:** Exercise `EngineBuilder` using in-memory `StoragePort`/`LockBackupPort`/`IdentityPort`/`ClockPort` + custom `CustomAdapter` mocks, verify `StreamFrameReader` and WASM `StreamDecoder` chunked EOF handling and `max_decompressed_bytes` enforcement, and typecheck generated `.d.ts` signatures in Node 22 ESM & CJS test harnesses.
3. **Fault-Injection & Privacy Gate:** Simulate mid-commit crashes, locked SQLite WAL DBs, and symlink loops to prove atomic rollback preserves exact SHA-256 byte identity; fuzz the redactor against API keys, private keys, and `agent-comms` connection codes, invite strings, and passphrase markers; validate structured Rust `Error` and WASM ABI error envelopes under depth/array exhaustion (`MAX_NESTING_DEPTH = 500`, `MAX_ARRAY_LENGTH = 65_536`).
4. **Repository Supply-Chain & Schema Hygiene Guards:**
   - Preserve existing SHA-pinned third-party Actions (`@<40-char-sha> # vX`), `actionlint`, `zizmor`, dependency-age policies, and `cargo deny` advisories/license checks across all `ExaDev` repos and `hookloom`.
   - Maintain CI byte-comparison checks (`xtask schema` diff guard) regenerating committed schemas cleanly from Rust definitions.
   - Maintain release-tag schema pinning documentation and multi-channel release publishing (`agent-session` library crates + `docs.rs` documentation on `crates.io`, standalone `agent-session-cli` GitHub Release binaries + Homebrew/Scoop formulas, and the Rust-generated `agent-session-wasm` npm SDK) alongside the SchemaStore PR gate (`prettier`, `typecheck`, `eslint`, `node ./cli.js check`, `node ./cli.js coverage`).

---

## 6. Refinement & Convergence Appendix

This implementation plan and DAG underwent eight structured critique-and-refinement cycles until automated DAG math checks and adversarial review produced zero remaining findings:

| Pass | Scope & Focus | Key Defects Uncovered & Resolved | Verification Outcome |
| :--- | :--- | :--- | :--- |
| **Pass 1** | Pure-Rust blueprint, cross-repo plans & baseline DAG | Defined crate tiers, pure-Rust `trilean`/`crossmap` refactors, `hookloom`/`agent-permissions`/`agent-comms`/`agent-shim` integration specs, SchemaStore catalog plan, and initial `N01`–`N26` DAG. | Diagnostic run flagged Wave-8 ordering clash (`N25 -> N26`) and missing `N02 -> N21` edge. |
| **Pass 2** | DAG soundness, WASM bounds & downstream guards | Moved `N26` downstream, added `N02 -> N21` (`trilean` WASM replay), added `agent-session-wasm` typed error envelopes and `MAX_NESTING_DEPTH = 500` / `MAX_ARRAY_LENGTH = 65_536` guards, tightened `crossmap` SchemaStore bundled fallback (`schemas/crossmap.bundled.schema.json`), enforced `<50ms` detached `hookloom` dispatch budget, added `**/.claude-use*.json` SchemaStore globs, updated critical path math, and purged historical draft project labels. | Checks 1–3 passed; Check 4 flagged omitted explicit `$dynamicAnchor` enumeration. |
| **Pass 3** | Cargo-DAG isomorphism, ASAP optimality & Cargo truth | Verified `ExaDev/trilean` `rust/Cargo.toml` (`edition = "2024"`, `rust-version = "1.99.1"`), aligned `N20` (read-only MCP) directly to `N14`/`N15` (without `N17`), aligned `N18` (CLI binary) to `N17`/`N19`/`N20`, scheduled every node onto its exact mathematical ASAP wave (`Waves 0–10`) advancing `N20`/`N21`/`N22` into Wave 5 (`4` symmetric 11-node critical paths), enumerated all 7 `$dynamicAnchor` hooks and 7 canonical harness IDs across Sections 2 & 5, specified exact `agent-shim` SchemaStore globs, and clarified Protobuf wire-level AST codec preservation. | Upgraded DAG check (`ASAP waves`, `Cargo-DAG isomorphism`) + Checks 1, 3, and 4 all passed cleanly. |
| **Pass 4** | Cross-repo field alignment & verb precision | Tightened `crossmap` transform verb, aligned `PermissionBehavior`/`PermissionMode`/`CanonicalToolName` mappings on `PermissionEventEntry`, harmonized `agent-comms` `DeliveryEvent` statuses (`Direct`/`Relayed`/`Queued` across `SentRoomMessage`/`SentDm`) and `EntryOrigin.extra_fields` / `annotations` provenance, added explicit raw URLs in Section 3.7 note, and aligned `N13` Protobuf wire-level AST naming. | Zero discrepancies across schemas, sibling contracts, or Cargo crate graph. |
| **Pass 5** | Adversarial zero-findings gate (v1 baseline) | Re-ran complete adversarial review, DAG cycle/ASAP/isomorphism verification (`26` nodes, `53` edges, `8/8` repos, sans-I/O `N16` purity, SchemaStore `N11` ordering, `100%` Mermaid-to-Table parity), Mermaid syntax validation, cross-document schema consistency, zero-runtime-code verification, and relative link checks. | Converged v1 baseline: 0 findings remaining. |
| **Pass 6** | Programmatic facade crate, WASM SDK & DAG `N01`–`N27` | Added `rust/crates/agent-session/` facade crate (`portable`/`native`/`watch`/`mcp-embed`), Section 2.1 public Rust API & SemVer governance (`#![deny(missing_docs)]`, `#[non_exhaustive]`, `cargo semver-checks`, sync-by-default with `tokio` strictly behind `mcp-embed`, `ResourceLimits`, 7 `SyncEvent` variants), full generated WASM SDK (`SessionRegistry`, `StreamDecoder`, `.d.ts` via `wasm-bindgen`/`tsify`), `rust/Cargo.toml` workspace layout alignment, injectable store ports & `CustomAdapter`, embeddable `McpRouter`, thin CLI shell (`N24`), expanded `N01`–`N27` DAG (`54` edges, ASAP Waves `0–10`, Freeze `F4`, `12` critical paths), and Section 5 feature-matrix/doctest/port-injection gates. | Hardened Check 2 (`27` nodes, `54` edges, `12` critical paths, `N16`/`N18`/`N21`/`N24` Cargo isomorphism) & Check 4 passed. |
| **Pass 7** | CLI/SDK/hookloom parity & diagnostics traceability | Added `diagnose_environment` (`HealthReport`) and `dry_run` options across Section 2.1 matching CLI `doctor` and TUI modal workflows; aligned Section 3.3 (`hookloom` `SessionRegistry` reuse) and Section 3.4 (`agent-session-wasm` SDK terminology). | Updated Check 4 cross-doc traceability gate passed cleanly. |
| **Pass 8** | Adversarial zero-findings gate (library release) | Verified 1-to-1 symbol parity with `ARCHITECTURE.md`, heading hierarchy, DAG acyclicity/ASAP optimality/Cargo isomorphism, Mermaid syntax, zero runtime code files, and relative link integrity. | **Converged: 0 findings remaining.** |
