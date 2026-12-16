# Agent Session Pure-Rust & Cross-Repository Implementation Plan

- **Document Status:** Canonical Implementation Plan & Dependency-Ordered DAG (v1.0.0)
- **Architecture Companion:** [`ARCHITECTURE.md`](ARCHITECTURE.md) (all architectural invariants, safety bounds, and schema contracts originate there)
- **Scope:** Ecosystem-wide pure-Rust architecture across all seven source repositories (`ExaDev/agent-session`, `ExaDev/trilean`, `ExaDev/crossmap`, `ExaDev/agent-permissions`, `ExaDev/agent-shim`, `Mearman/hookloom`, and `ExaDev/agent-comms` — with only `agent-comms`'s browser web console SPA `src/bridges/user/web/{frontend/,vite.config.ts}` remaining TypeScript), publishing CI-generated programmatic libraries for Rust (`crates.io`), Python (`PyPI`, `abi3-py311`), Node.js native (`napi-rs`), and isomorphic npm (`wasm-bindgen` via `wasm-npm` `#init`), plus CLI/TUI/MCP surfaces and `SchemaStore/schemastore` catalog registration

---

## 1. Implementation Strategy & Pure-Rust Governance

Every workspace crate across `ExaDev/agent-session`, `ExaDev/trilean`, `ExaDev/crossmap`, `ExaDev/agent-permissions`, `ExaDev/agent-shim`, `Mearman/hookloom`, and `ExaDev/agent-comms` shares one unified pure-Rust engineering standard (`rust/Cargo.toml`):

- **Zero Non-Rust Runtime or Maintenance Code Across All 7 Source Repos (1 Scoped Browser Exception):**
  - Standardize all seven source repositories on Rust **Edition 2024**, MSRV **`1.99.1`** (`[workspace.package] rust-version = "1.99.1"` in `rust/Cargo.toml`), `[workspace.lints.rust]` `unsafe_code = "forbid"` on core crates (`deny` only where FFI bindings require localized allowance), and `[workspace.lints.clippy]` (`dbg_macro = "deny"`, `unwrap_used = "deny"`, `expect_used = "deny"`, `panic = "deny"`).
  - Replace Node/pnpm/ESLint/Vitest/Python maintenance scripts across all seven source repositories with pure-Rust **`xtask`** crates, `cargo fmt` / `cargo clippy` / `cargo deny` / `cargo semver-checks`, and Rust-native release pipelines (`release-plz` / `cargo-dist` / `cocogitto`). The sole permitted TypeScript source across all seven repositories is `ExaDev/agent-comms`'s static browser web console SPA (`src/bridges/user/web/frontend/` and `src/bridges/user/web/vite.config.ts`).
- **Direct Native Cargo Linkage Between Sibling Repos:** `Mearman/hookloom`, `ExaDev/agent-permissions`, `ExaDev/agent-comms`, and `ExaDev/agent-shim` link `agent-session`, `crossmap`, and `trilean` directly as native Rust Cargo crates — eliminating WASM overhead, serialization hops, and subprocess spawning across the entire internal ecosystem.
- **Pure-Rust CI-Generated Multi-Language Libraries & Host-Plugin Entrypoints:** Zero hand-authored Python, JavaScript, or TypeScript library code is committed in git. Every distributed Python wheel (`PyO3` + `maturin` `abi3-py311` + `pyo3-stub-gen`), native Node-API addon & Pi/OpenCode plugin (`napi-rs` emitting `.node`, JS wrappers, `.d.ts`), and isomorphic npm WASM package (`wasm-bindgen` + `tsify` + `wasm-npm` `#init` emitting `.wasm`, base64 `atob` Node/Bun loaders, `import.meta.url` browser loaders, `.d.ts`) compiles ephemerally into gitignored build directories and publishes cleanly during CI release workflows.
- **Programmatic Library API & SemVer Governance:**
  - Separate the publishable library facade crate (`agent-session`, enforcing `#![deny(missing_docs)]`) from the standalone binary crate (`agent-session-cli`) so library embedders never pull CLI (`clap`) or TUI (`ratatui`/`crossterm`) dependencies.
  - Mark extensible public enumerations and option builders `#[non_exhaustive]`; require `Send + Sync + 'static` across `Engine`, `PortableEngine`, and injectable port traits; forbid process-global mutable singletons and host-aborting signal/panic unwinds; gate API compatibility in CI via `cargo semver-checks`.
  - Keep future additional bindings (`UniFFI`, C-ABI) strictly additive in sibling binding crates without altering core Rust APIs.
- **Cross-Runtime JSON Precision Parity:** Enable `serde_json` features `["float_roundtrip", "raw_value"]` everywhere so numeric bounds, canonical JSON (RFC 8785), and Python/Node/WASM exchanges match ECMAScript `JSON.parse` / `JSON.stringify` bit-for-bit (mirroring `trilean` and `crossmap`).
- **Dual Target Split (Native Binary/Library + `wasm32` Core):** Pure sans-I/O crates and `agent-session` (`default-features = false`) MUST compile cleanly under `--target wasm32-unknown-unknown` with zero OS filesystem, process, network, `tokio`, or C-SQLite dependencies (`sqlite3` / `rusqlite` native C bindings stay strictly quarantined inside native I/O crates).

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
    │   ├── agent-session-core/            # Tier 1 (wasm32-clean): Graph/DAG/stream IR, TunnelEnvelope, SyncCursor, pluggable RedactionRule, queries
    │   ├── agent-session-mapper/          # Tier 1 (wasm32-clean): crossmap + trilean declarative mapper & HarnessExtensionManifest executor
    │   ├── agent-session-codecs/          # Tier 1 (wasm32-clean): Sans-I/O parsers/encoders for all 7 harnesses (bytes/rows -> IR)
    │   ├── agent-session-store/           # Tier 2 (native OS): Atomic rename, advisory locks, SQLite/WAL, zstd, dirty-journal gate, BackupRetentionPolicy, ports
    │   ├── agent-session-adapters/        # Tier 2 (native OS): Live 7-harness storage adapters + programmatic CustomAdapter registration
    │   ├── agent-session-sync/            # Tier 2 (native OS): Bidirectional Projection Ledger, delta sync, hook fast-path, cancellation, SyncEvent stream
    │   ├── agent-session/                 # Tier 2/3 Public Library Facade (`default-features = false` wasm32-clean; native/watch/mcp-embed)
    │   ├── agent-session-mcp/             # Tier 2/3 MCP Surface: Read-only stdio server + embeddable MCP router/handlers (`mcp-embed`)
    │   ├── agent-session-tui/             # Tier 3 (TUI surface over `agent-session` facade): Interactive session browser, tree/DAG inspector, modals
    │   └── agent-session-cli/             # Tier 3 (thin binary shell): `agent-session` CLI delegating to `agent-session` + `agent-session-tui`
    ├── bindings/
    │   ├── agent-session-wasm/            # wasm-bindgen cdylib + tsify over Tier-1 crates ONLY, feeding `@exadev/agent-session` ("." & "./wasm") via wasm-npm
    │   ├── agent-session-napi/            # napi-rs cdylib feeding `@exadev/agent-session` ("./native") with zero host-signal hooks
    │   └── agent-session-py/              # PyO3 + maturin abi3-py311 (Python >=3.11) + pyo3-stub-gen PyPI wheels + .pyi stubs (Profile A + Profile B)
    ├── tests/
    │   └── agent-session-conformance/     # Corpus runner verifying schema fidelity, library parity, round-trips, sync invariants, & FFI parity
    └── xtask/                             # Schema diff check, wasm-npm / N-API / PyO3 packaging, publint/attw, SemVer/release & SHA-pinning verification
```

### Detailed Crate Contracts

| Crate | Tier / `wasm32` | Core Dependencies | Key Responsibilities & Public Surface |
| :--- | :--- | :--- | :--- |
| **`agent-session-schema`** | Sans-I/O (Yes) | `serde`, `serde_json`, `jsonschema` (`default-features = false`, zero HTTP clients) | Strongly typed structs/enums for `AgentSession`, 16 `SessionEntry` variants, 7 `ContentBlock` types, `StreamFrame`, `HarnessExtensionManifest`, `ExtensionDeclarationMap`; strictly offline built-in Draft 2020-12 `$dynamicRef` + two-pass embedded schema validator covering all 7 anchors (`#extHarnessName`, `#extCanonicalToolName`, `#extDegradationCode`, `#extHarnessStateMap`, `#extCustomEntry`, `#extOpaqueBlock`, `#extStreamHarnessState`); enforces full `$id#/$defs/...` URI compliance. |
| **`agent-session-core`** | Sans-I/O (Yes) | `agent-session-schema`, `trilean-eval`, `sha2`, `flate2` (pure Rust `miniz_oxide`), `base64` | Tree/DAG normalization (`parent_id`/`logical_parent_id`), Claude `message.id` streaming deduplication, Codex dual-channel `codex_ui_mirror` folding, `IncompleteTail` partial-line watermark handling, 7-frame stream checkpoint rotation (`header`, `stream`, `entry`, `artifact`, `harness_state`, `cursor`, `tunnel_envelope`), `TunnelEnvelope` encode/decode with SHA-256 verification, `FidelityReport` lowering engine, `SyncCursor` pure delta-plan calculator, pluggable `RedactionRule` / pattern-bundle sanitizer, and cross-harness transcript queries (`userRequest`, `toolsThisTurn`, `latestToolCall`, `toolOutcomes`). |
| **`agent-session-mapper`** | Sans-I/O (Yes) | `agent-session-schema`, `crossmap`, `trilean-eval`, `trilean-json-shape` | Evaluates `HarnessExtensionManifest.declarative_mappings` via `crossmap`, translates `trilean` filter predicates for search/sync/redaction gates, binds bidirectional `ExtensionToolMapping` aliases, and enforces `extensions.*.required` policy. |
| **`agent-session-codecs`** | Sans-I/O (Yes) | `agent-session-core`, `agent-session-mapper`, `prost` + custom pure-Rust wire-level AST codec | Pure memory-to-IR and IR-to-memory codecs for Codex (`.jsonl` + `state_5` row structs), Claude Code (`jsonl` + `.meta.json` + task/team structs), Pi (`v1`/`v2`/`v3` + `custom`), AGY (`steps`/`summary` preserving unknown fields & omitted defaults verbatim via wire-level AST + `EntryOrigin.raw_protobuf_b64`/`AgyHarnessState.raw_summary_protobuf_b64` + `annotations/*.pbtxt`), T3 Code (CQRS row structs), Strix (`agent_messages` + `AgentCoordinator` JSON), Kilo (V1/V2 row structs), and `x-*` manifest extensions. |
| **`agent-session-store`** | Native OS (No) | `agent-session-schema`, `rusqlite` (bundled WAL), `zstd`, `fs2`/`fd-lock`, `notify` | Defines injectable `StoragePort`, `LockBackupPort`, `IdentityPort`, and `ClockPort` traits plus default OS implementations: exclusive advisory locking; atomic temp-file + `sync_all()` + rename writes; SQLite transaction helper; `.jsonl.zst` streaming bounded by `max_decompressed_bytes`; transactional pre-mutation backup/rollback journal (`pending` $\to$ `snapshotted` $\to$ `committed`/`rolled_back`) with **dirty-journal crash-recovery gate** (`IntegrityMismatchError` on unfinalized `snapshotted` journals) and configurable **`BackupRetentionPolicy`** (`max_backups_per_session`, `max_backup_age`, `max_backup_bytes`); `agent-shim` identity root & symlink resolver respecting `CLAUDE_CONFIG_DIR` and `CLAUDE_CODE_TASK_LIST_ID`. |
| **`agent-session-adapters`** | Native OS (No) | `agent-session-codecs`, `agent-session-store` | Wires native discovery & storage I/O per harness alongside programmatic `CustomAdapter` trait registration: follows farm `projects` symlinks; skips `.superseded-*`/`.orphaned-*` as live Claude sessions; extracts AGY `brain/*.md`; reads/writes Strix `agents.db` + `.state/agents.json` + `approval-history/<hash>.jsonl` and Kilo V1/V2 SQLite + Git `snapshot/`. |
| **`agent-session-sync`** | Native OS (No) | `agent-session-adapters`, `agent-session-core` | Single-mode bidirectional delta sync orchestrator with **Bidirectional Projection Ledger** (`(canonical_entry_id <-> (target_harness, projected_native_id, projected_content_hash))`) preventing echoes when targets mint new native IDs (e.g. Claude UUIDs); exposes `sync_once`, `sync_hook_event`, cooperative cancellation/deadline tokens, and observable `SyncEvent` streams; active-writer lock avoidance, Strix `(row_count, first_row_id, first_row_hash)` destructive compaction epoch detection, concurrent `fork_branch` resolution, and automatic multi-target rollback on failure. |
| **`agent-session-mcp`** | Embeddable / Native OS (No) | `agent-session-core`, `agent-session-adapters`, `tokio` | Read-only-by-default MCP server and embeddable `McpRouter` / `McpHandlers` (`agent-session://sessions`, `agent-session://sessions/{id}`, `session_list`, `session_search`, `session_read`, `session_handoff`) applying strict secret redaction & keeping write tools disabled by default. |
| **`agent-session`** | Public Library Facade (`portable` yes / `native` optional) | `agent-session-schema`, `agent-session-core`, `agent-session-mapper`, `agent-session-codecs`; optional `agent-session-sync`, `agent-session-mcp` | Primary public Rust library crate (`crates.io` library entry; zero `clap`/`ratatui` deps): exposes ergonomic `PortableEngine`, `Engine`, `EngineBuilder`, `StreamFrameReader`, `ResourceLimits`, `BackupRetentionPolicy`, `RedactionRule`, structured `Error`/`ErrorKind`, `#[non_exhaustive]` option structs, injectable ports (`StoragePort`, `LockBackupPort`, `IdentityPort`, `ClockPort`), `CustomAdapter`, and `CodecHook` under `#![deny(missing_docs)]` and `cargo semver-checks`. |
| **`agent-session-wasm`** | WASM FFI (Yes) | `agent-session-schema`, `agent-session-core`, `agent-session-mapper`, `agent-session-codecs`, `wasm-bindgen`, `tsify`, `js-sys` | Profile A sans-I/O WASM core linking **Tier-1 crates directly** (physically incapable of pulling native I/O) powering `"."` & `"./wasm"` exports of **`@exadev/agent-session`** via `wasm-npm` `#init`: exports stateful `SessionRegistry` & `StreamDecoder` handles plus `validateSession`, `validateStreamFrame`, `validateManifest`, `decodeNativeTranscript`, `encodeNativeTranscript`, `convertSession`, `planDeltaSync`, `queryTranscript`, `extractPermissionEvents`, `filterEntries`, `diffSessions`, `buildHandoff`, and `redactSession`, with structured error envelopes (`code`, `message`, `path`, `recoverable`), memory guards (`MAX_NESTING_DEPTH = 500`, `MAX_ARRAY_LENGTH = 65_536`), and Rust-generated `.d.ts` bindings (zero hand-written JS/TS in git). |
| **`agent-session-napi`** | Node Native FFI (No) | `agent-session` (`features = ["native", "watch"]`), `napi`, `napi-derive` | Native N-API addon powering `"./native"` of **`@exadev/agent-session`** with prebuilt `.node` binaries + generated `.js`/`.d.ts`: exposes `Engine`, `StreamFrameReader`, `discoverSessions`, `diagnoseEnvironment`, `syncOnce`, `syncHookEvent`, `watchSessions`, `createBackup`, `rollbackBackup`, direct SQLite WAL/`.jsonl.zst` access, dirty-journal inspection, and typed `Error` objects in Node 22+ and Bun with zero subprocess spawning and zero host signal-handler or process-abort interference. |
| **`agent-session-py`** | Python Native FFI (No) | `agent-session` (`features = ["native", "watch"]`), `pyo3` (`abi3-py311`), `pyo3-stub-gen` | Pure-Rust `maturin` **`abi3-py311`** (`requires-python = ">=3.11"`) extension module emitting Linux/macOS/Windows wheels + auto-generated `.pyi` stubs & `py.typed` covering both Profile A & Profile B (`PortableEngine`, `Engine`, `StreamFrameReader`, `diagnose_environment`, `sync_once`, `watch_sessions`, `rollback_backup`, typed exceptions), releasing the GIL cleanly during I/O with zero signal interference and zero `.py` source files committed in git. |
| **`agent-session-tui`** | Native TUI (No) | `agent-session` (`features = ["native", "watch"]`), `ratatui`, `crossterm` | Four-view interactive TUI (session/identity browser with `trilean` filter bar, tree/DAG/stream explorer, fidelity/raw/tunnel inspector, dry-run mutation preview & confirmation) built strictly over the public `agent-session` facade library per `ADR-09`. |
| **`agent-session-cli`** | Native CLI (No) | `agent-session` (`features = ["native", "watch", "mcp-embed"]`), `agent-session-tui`, `clap` | Thin standalone binary shell (`agent-session`) dispatching `convert`, `sync`, `validate`, `inspect`, `diff`, `doctor`, `backup`, `rollback`, `ext`, `tui`, and `mcp` with structured JSON output and exact 9-error-kind-mapped exit codes `0`–`4`. |

### 2.1 Programmatic Library API Blueprint (Rust, Python & Isomorphic npm SDKs)

All foreign-language SDKs are **purely CI-generated artifacts** produced from Rust crates by Rust `xtask`, `wasm-bindgen`, **`wasm-npm`**, `napi-rs`, `PyO3`, `maturin`, and `tsify` into gitignored build directories (`dist/`, `target/`, `wheels/`), with **zero hand-written non-Rust runtime code committed in git**:

1. **Rust Library Crate (`agent-session` on `crates.io` & `docs.rs`):**
   - **Cargo Feature Matrix & Sync-by-Default Concurrency:** `agent-session` (`default-features = false`, **`portable`**) compiles sans-I/O and `wasm32`-clean; default **`native`** adds storage, adapters, and synchronous `Engine::sync_once`/`sync_hook_event` with zero `tokio` runtime requirement; **`watch`** / **`mcp-embed`** opt into filesystem watch streams (`SyncEvent`) and in-process `tokio`-backed MCP routing (`McpRouter`). `cargo add agent-session` links zero CLI/TUI crates; `cargo install agent-session-cli` (or `cargo-dist` prebuilt releases) installs the standalone CLI/TUI/MCP binary.
   - **Core Rust Surface (100% Parity with `ARCHITECTURE.md` Section 6.1):** `PortableEngine::builder()` (offline `ExtensionRegistry`, `declarative_mappings`, `CodecHook`, `RedactionRule`, `ResourceLimits { max_nesting_depth: 500, max_array_length: 65_536, max_frame_bytes, max_decompressed_bytes }`); `Engine::builder()` (injectable `StoragePort`, `LockBackupPort`, `IdentityPort`, `ClockPort`, `BackupRetentionPolicy`, `CustomAdapter`); `#[non_exhaustive]` options/events/errors (`ConvertOptions { dry_run, .. }`, `SyncOptions { dry_run, .. }`, `RedactOptions`, `HandoffOptions`, `StreamFrameReader`, `HealthReport`, `SyncEvent` [`Discovered`, `Deferred`, `CompactionEpochAdvanced`, `ConflictBranched`, `Committed`, `RolledBack`, `IncompleteTail`], and 9-variant `Error`/`ErrorKind` [`ValidationError`, `IoError`, `LockContentionDeferred`, `ConflictError`, `RequiredExtensionRefusal`, `StrictLosslessRefusal`, `IntegrityMismatchError`, `ResourceLimitExceeded`, `CodecError`]); and complete methods covering all six capability groups: `parse_session`, `parse_stream_frame`, `serialize_session`, `validate_session`, `validate_manifest`, `compose_extension_registry`, `decode_native`, `encode_native`, `convert_session`, `plan_delta_sync`, `apply_sync_plan`, `sync_once`, `sync_hook_event`, `watch_sessions`, `traverse_active_branch`, `list_streams`, `query_transcript`, `extract_permission_events`, `filter_entries`, `diff_sessions`, `build_handoff`, `redact_session`, `discover_sessions`, `diagnose_environment`, `register_manifest`, `register_declarative_mapper`, `register_custom_codec`, `register_custom_adapter`, `create_backup`, `verify_backup`, `rollback_backup`, and `list_backups`.
2. **Python Native Library (`agent-session` on PyPI via `PyO3` + `maturin` `abi3-py311` + `pyo3-stub-gen`):**
   - Pure-Rust crate (`bindings/agent-session-py`) targeting `requires-python = ">=3.11"` (`abi3-py311` matching `ExaDev/crossmap`) covering **both Profile A & Profile B** at native Rust speed (`PortableEngine`, `Engine`, `StreamFrameReader`, `sync_once`, `diagnose_environment`, `redact_session`, iterator-based `watch_sessions`), releasing the Python GIL during I/O, mapping `ErrorKind` variants cleanly to typed Python exceptions with zero process-global signal handlers or panics, and generating `.pyi` type stubs & `py.typed` automatically during build with zero `.py` library files in git.
3. **Unified Isomorphic & Native npm Package (`@exadev/agent-session` via `wasm-npm` + `wasm-bindgen` + `napi-rs` + `tsify`):**
   - Single CI-generated npm package combining ExaDev's shared `wasm-npm` `#init` generator over `bindings/agent-session-wasm` (Profile A) with `bindings/agent-session-napi` (Profile B) under conditional `package.json` `"exports"` and `"imports"`:
     - **`"@exadev/agent-session"` (`"."` — 100% isomorphic Profile A default via `wasm-npm` `#init`):** Routes `package.json` `"imports": { "#init": { "workerd": "./dist/init.workerd.js", "node": "./dist/init.node.js", "default": "./dist/init.browser.js" } }`, where `init.node.js` synchronously decodes base64-embedded WASM via `atob` (`initSync`, reading zero files and bundling cleanly into single-file servers) and `init.browser.js` uses `new URL("./agent_session_wasm_bg.wasm", import.meta.url)` — guaranteeing identical sans-I/O Profile A behavior across **browser, `workerd`, Deno, Bun, Node 22+, `webpack`, `esbuild`, and `vite`** with zero N-API/WASM behavioral drift on `"."`! Exposes `SessionRegistry`, `StreamDecoder`, `validateSession`, `validateStreamFrame`, `validateManifest`, `decodeNativeTranscript`, `encodeNativeTranscript`, `convertSession`, `planDeltaSync`, `queryTranscript`, `extractPermissionEvents`, `filterEntries`, `diffSessions`, `buildHandoff`, and `redactSession`.
     - **`"@exadev/agent-session/native"` (`"./native"` — Node 22+ & Bun Profile B):** Resolves to prebuilt `.node` native addon binaries (`napi-rs`) exposing full OS storage, locking, SQLite WAL/`.jsonl.zst` adapters, dirty-journal checks, `BackupRetentionPolicy`, rollback, and filesystem watch streams (`Engine`, `discoverSessions`, `diagnoseEnvironment`, `syncOnce`, `watchSessions`, `createBackup`, `rollbackBackup`) in-process without subprocess overhead or host-aborting signal handlers.
     - **`"@exadev/agent-session/wasm"` (`"./wasm"` — explicit portable WASM alias):** Explicitly resolves to the `wasm-npm` bundle for callers pinning explicit WASM imports.
4. **Isomorphic Sibling Library Packages (Preserving Existing Package Names Across Ecosystems):**
   - **`ExaDev/trilean` (npm `trilean` + PyPI `trilean` [`abi3-py311`] + Cargo `trilean-eval`/`wasm-npm`):** Publishes unscoped **`trilean`** (plus companion packages `trilean-regex`, `trilean-sql`, `trilean-linear`) via `wasm-npm` `#init` as a **100% isomorphic WASM package** across browser, `workerd`, Deno, Bun, and Node (`pathMatches`, `startsWith`, `endsWith`, `anyMatch`, `allMatch`, `evaluate`, plus `./schemas/trilean.schema.json`), alongside `crates/trilean-py` Python wheels (`abi3-py311` + generated `.pyi`).
   - **`ExaDev/crossmap` (npm `crossmap` + PyPI `crosswalk-codec` [`abi3-py311`] + Cargo `crossmap`/`crossmap-cli`):** Publishes unscoped **`crossmap`** via `wasm-npm` `#init` as a **100% isomorphic WASM package** (preserving `./schemas/*.schema.json` and thin CLI entrypoint), alongside `bindings/crossmap-py` (`crosswalk-codec`, `requires-python = ">=3.11"`, `abi3-py311` + `.pyi`).
   - **`ExaDev/agent-permissions` (npm `agent-perms`):** Retains unscoped **`agent-perms`** with **100% isomorphic sans-I/O `wasm-bindgen` + `wasm-npm` `#init` exports** (`parsePolicy`, `evaluateToolCall`, `extractPermissionEvents`, `replayCalls`, `suggestRules`, preserving `./agent-permissions.schema.json`), paired with standalone native **`agent-perms`** and **`agent-perms-mcp`** Rust binaries.
   - **`ExaDev/agent-shim` (npm `agent-shim`):** Preserves standalone native **`agent-shim`** and **`claude-use`** binaries plus **`"./wasm"`** isomorphic `wasm-npm` browser/edge evaluation helpers from `bindings/agent-shim-wasm`.
   - **`ExaDev/agent-comms` (npm `agent-comms`):** Preserves unscoped **`agent-comms`**, exposing an **isomorphic `"./protocol"` `wasm-npm` subpath** (mesh envelope & `agent_session_id` pointer parsing/formatting usable inside browser SPAs, workers, Deno, Bun, and Node) alongside `bindings/agent-comms-napi` native host-plugin entrypoints (`default` Pi `ExtensionAPI` and `AgentCommsPlugin` OpenCode).

---

## 3. Cross-Repository Implementation Plans

**Cross-Repo Language & Release Standard:** All seven source repositories (`ExaDev/agent-session`, `ExaDev/trilean`, `ExaDev/crossmap`, `Mearman/hookloom`, `ExaDev/agent-permissions`, `ExaDev/agent-comms`, `ExaDev/agent-shim`) converge on **100% pure Rust** source trees (with one explicitly scoped exception: `ExaDev/agent-comms`'s browser web console SPA in `src/bridges/user/web/frontend/` and `src/bridges/user/web/vite.config.ts`). Rust sibling repositories link `trilean`, `crossmap`, and `agent-session` directly as native Cargo dependencies (no internal WASM hop); Rust `xtask`, `cocogitto`, `release-plz`, and `cargo-dist` automate schema emission, `abi3-py311` PyO3 wheels, `wasm-npm`/`napi-rs` npm packages, and standalone binaries without hand-written JS/TS/Python build/maintenance scripts.

### 3.1 `ExaDev/trilean` (100% Pure Rust + Predicate Extensions + Canonical Schema URL)

- **Pure-Rust Consolidation & Multi-Language Generation:**
  - Eliminate all hand-authored runtime source in `packages/{trilean,trilean-regex,trilean-sql,trilean-linear}`: make Rust workspace crates (`trilean-eval`, `trilean-json-shape`, `trilean-regex`, `wasm-npm`, plus migrated `trilean-sql` / `trilean-py`) the single source of truth.
  - Extend `rust/xtask` + `crates/wasm-npm` to generate the **100% isomorphic npm `trilean`** package (`wasm-bindgen` + `tsify` + `#init`, zero `node:*` imports, generated `.d.ts` + `.wasm` + `package.json`, preserving `./schemas/trilean.schema.json`), and add pure-Rust `crates/trilean-py` (`PyO3` + `maturin` `abi3-py311` + `pyo3-stub-gen`) publishing **`trilean`** on PyPI (`requires-python = ">=3.11"`).
- **Predicate & Expression Extensions for `crossmap` / `agent-session`:**
  - Add glob/path matching operators (`pathMatches`, `startsWith`, `endsWith`) and set/array quantifiers (`anyMatch`, `allMatch`) in `trilean-eval/src/tree.rs` so `crossmap` element gates and `agent-session` search/redaction/sync predicates evaluate without imperative host callbacks.
  - Keep strict `MAX_NESTING_DEPTH = 500`, `MAX_ARRAY_LENGTH = 65_536`, `float_roundtrip`, `raw_value`, and RFC 8785 canonical JSON emission.
- **Canonical Schema URL Standardization:**
  - Commit `schemas/trilean.schema.json` in `ExaDev/trilean` generated directly by `rust/xtask/src/schemas.rs`.
  - Change `published_schema()` `$id` from `https://cdn.jsdelivr.net/npm/trilean@{version}/schemas/trilean.schema.json` to **`https://raw.githubusercontent.com/ExaDev/trilean/main/schemas/trilean.schema.json`** across schema, docs, and conformance checks (keep release tags & tarball asset uploads intact for tag-pinned consumers).
  - Do **not** register `trilean.schema.json` as an auto-matched `fileMatch` entry in SchemaStore (it is an embeddable predicate grammar lacking root `"$schema"`).

### 3.2 `ExaDev/crossmap` (100% Pure Rust + Engine Extensions + SchemaStore)

- **Pure-Rust Consolidation & Multi-Language Generation:**
  - Delete hand-authored mapping/binding glue in `bindings/crossmap-wasm/js/*.js`, `bindings/crossmap-py/python/crosswalk_codec/*.py`, and legacy TS wrappers: make `crates/crossmap` (`default-features = false` pure core) and `crates/crossmap-cli` authoritative.
  - Upgrade `rust/xtask/src/npm.rs` using `wasm-npm` `#init` to CI-generate the **100% isomorphic npm `crossmap`** package (`bin: { "crossmap" }`, `./schemas/*.schema.json`) and upgrade `bindings/crossmap-py` (`crosswalk-codec`, `PyO3` `abi3-py311` + `maturin` + `pyo3-stub-gen`, `requires-python = ">=3.11"`) with zero committed `.js`/`.py` library source.
  - Upgrade `trilean` and `json-shape` dependencies in `rust/Cargo.toml` to the updated pure-Rust `ExaDev/trilean` crates (`trilean-eval` + `trilean-json-shape`).
- **Format & Codec Extensions for `agent-session`:**
  - Extend `rust/crates/crossmap/src/{crosswalk.rs,executor.rs,ops/,validate.rs}` with:
    1. **Lossless Unmapped Residue Capture (`residue` / `keep_unmapped`):** Bidirectional capture of unmapped sibling properties into `EntryOrigin.extra_fields` and deterministic replay on inverse decode.
    2. **Tagged Union / Record Dispatch (`union` / `cases` gated by `trilean`):** Enables one crosswalk to dispatch heterogeneous `SessionEntry` (`kind`) and `ContentBlock` (`type`) records without brittle flat rules.
    3. **Recursive / Nested Tree & Array Transforms (`recurse` / nested wildcards):** Transforms nested `ExecutionStream`, sub-blocks inside `ToolResultBlock.content`, and tree parent/child remapping.
    4. **Custom Codec Registry Hooks (`codec` op / extensible formatters):** Allows host callers like `agent-session-mapper` to register deterministic reversible codecs (e.g. Base64-wire blobs, RFC 3339 timestamps, tool-name alias tables from `ExtensionToolMapping`).
- **Canonical Schema URL & SchemaStore Readiness:**
  - Update `rust/crates/crossmap/src/schema.rs` `schema_id()` to **`https://raw.githubusercontent.com/ExaDev/crossmap/main/schemas/crossmap.schema.json`** and `trilean_schema_id()` / `TRILEAN_VERSION` reference to **`https://raw.githubusercontent.com/ExaDev/trilean/main/schemas/trilean.schema.json`**.
  - Update `README.md`, `docs/format.md`, `docs/usage.md`, and `packages/crossmap/test/fixtures/consignment.crosswalk.json` (plus formalize `*.crosswalk.json` filename glob).
  - Verify SchemaStore `node ./cli.js check` Ajv resolution against the external `trilean.schema.json` `$ref`; if SchemaStore CI disallows cross-origin `$ref` lookup during schema validation, generate and commit an `xtask`-verified self-contained `schemas/crossmap.bundled.schema.json` (inlining `trilean` `$defs` via automated diff guard) and point `catalog.json` to that verified artifact during `N11`.

### 3.3 `Mearman/hookloom` (Pure-Rust Rewrite + Native Cargo Linkage + SchemaStore)

- **100% Pure-Rust Rewrite (`crates/{hookloom-core,hookloom-cli,hookloom-xtask}`):**
  - Replace all TypeScript/Node runtime and build scripts (`src/*.ts`, `scripts/write-schema.ts`, `package.json` runtime code) with a single pure-Rust workspace producing the native `hookloom` binary (distributed via `cargo-dist` release artifacts + thin platform binary npm wrapper if desired) and Rust `xtask` schema emitter.
  - Link `agent-session` directly as a **native Cargo dependency** (`agent-session` default `native` features for local CLI/daemon dispatch; `agent-session` `portable` inside sans-I/O unit-test suites), calling `Engine` / `PortableEngine` synchronously in-process with zero WASM overhead and zero subprocess spawning for transcript inspection.
- **Unify Both Claude-Only Transcript Parsers:**
  - Replace legacy Claude JSONL parsing in `src/examples/transcript.ts` (used by `browser-close`) and `src/dispatch/repeat.ts` (`latestToolCall` for `dropStalledStop`) directly inside the new Rust crates with `Engine::decode_native` + `query_transcript`, reusing an instance-scoped `Engine` / `ExtensionRegistry` across daemon hook invocations across `claude`, `codex`, and `antigravity`.
- **Canonical `session.id` State Keying & `x-hookloom` Extension:**
  - Upgrade `hookloom-core` state key derivation so `(harness, native_session_id)` $\to$ canonical `session.id` cursor bindings preserve `repeat`, `pressure`, and `dropStalledStop` records across harness switches under canonical session identity.
  - Emit and validate `x-hookloom.agent-session-ext.json` (`CustomEntry` `custom_type: "x-hookloom.event.v1"`, `harness_state["x-hookloom"]`).
- **Lifecycle Delta Sync Triggers Respecting Harness Timing Contracts:**
  - Ship a built-in `agent-session-sync` hook module attaching to `Stop`, `PostCompact`, `SubagentStop`, `PostInvocation`, and `SessionStart`.
  - Use async hook signaling on Claude Code/Codex where supported; for `SessionEnd` (`1.5s` Claude cap / `3s` Codex shutdown cap) and Antigravity (`synchronous only`, 30s default, strict camelCase protojson exit `0`), either execute a bounded non-blocking in-process flush or spawn `hookloom`'s own self-contained detached **`hookloom _sync-worker`** subcommand calling `agent_session::Engine::sync_hook_event` directly (with uninherited stdio, `<5ms` Rust dispatch latency, zero dependency on external `agent-session-cli`), returning `{}` immediately without violating tight shutdown windows.
- **Canonical Schema URL & SchemaStore:** Replace `scripts/write-schema.ts` with `hookloom-xtask` emitting committed `schemas/registry.schema.json` with `$id: https://raw.githubusercontent.com/Mearman/hookloom/main/schemas/registry.schema.json` (CI-diff-guarded), update `README.md` (removing `unpkg.com`), and register `**/hookloom/registry.json` in SchemaStore.

### 3.4 `ExaDev/agent-permissions` (Pure-Rust Rewrite + Isomorphic `agent-perms` SDK + SchemaStore)

- **Pure-Rust Workspace + Isomorphic `agent-perms` Preservation:**
  - Expand the existing conformance-only `rust/` workspace (`tests/agent-perms-conformance`) into a complete pure-Rust workspace replacing all TypeScript CLI/policy/MCP code (`src/**/*.ts`, `tsdown.config.ts`):
    - `crates/agent-perms-core`: Sans-I/O policy evaluator, classifier, replay analyzer, and rule suggester linking `trilean` (`trilean-eval`) and `agent-session` (`default-features = false`, `portable`) directly as native Cargo crates.
    - `crates/agent-perms-cli` + `crates/agent-perms-mcp` + `crates/agent-perms-xtask`: Standalone native `agent-perms` & `agent-perms-mcp` binaries linking `agent-session` (`native`) plus Rust schema generator.
    - `bindings/agent-perms-wasm`: Pure-Rust `wasm-bindgen` + `tsify` crate generating the **100% isomorphic `agent-perms` npm library** via `wasm-npm` `#init` (preserving `./agent-permissions.schema.json`) with zero committed TS/JS files in git.
- **Canonical Schema URL & SchemaStore Migration:**
  - Keep existing `$id` (`https://raw.githubusercontent.com/ExaDev/agent-permissions/main/agent-permissions.schema.json`) emitted directly by `agent-perms-xtask` while **preserving Draft-07 schema compatibility** (`"$schema": "http://json-schema.org/draft-07/schema#"`), update `README.md` (currently using `releases/latest/download/...`), `.agents/permissions.json`, `spec/examples/*.json`, and Rust conformance tests to reference the single raw GitHub URL (preserving `cargo-dist` release-asset uploads for tag-pinned consumers).
  - Fix stale `SchemaStore` `catalog.json` entry (`Mearman/agent-permissions` $\to$ `ExaDev/agent-permissions`).
- **Taxonomy & Cross-Harness Replay Alignment:**
  - Map `PermissionBehavior` (`allow` $\to$ `allow: true`, `deny` $\to$ `allow: false`, `ask` $\to$ `allow: null` + prompt metadata in `EntryBase.annotations`), `PermissionMode`, and `CanonicalToolName` cleanly between `agent-perms-core` and `agent-session`'s `PermissionEventEntry` (`allow`, `action`, `scope`, `rule_source`, `user_deny_instruction`, `target`, `summary`, `content`).
  - Upgrade transcript replay & rule suggestion (`extract_permission_events` + `trilean` evaluation), replacing fragile English string matching on Claude `tool_result` errors with normalized `PermissionEventEntry` + `ToolExecutionEntry` outcomes across all 7 harnesses.

### 3.5 `ExaDev/agent-comms` (Pure-Rust Core + `napi-rs` Host-Plugin Entrypoints + Scoped Web Console Exception)

- **Pure-Rust Core Completion & Single Scoped TS Exception:**
  - Expand the existing conformance-only `rust/` workspace (`tests/agent-comms-conformance`) into full Rust crates migrating all Node/TypeScript core, CLI, MCP, bridge, and web backend (`src/bridges/user/web/{server,router,actions,pairing-*}.ts`) orchestration into pure Rust linking `agent-session` directly via Cargo, removing TypeScript daemon/bridge logic from git.
  - **Explicitly Scoped TS Exception:** The browser web console SPA (`src/bridges/user/web/frontend/` and `src/bridges/user/web/vite.config.ts`, bundling React, PWA assets, and `mesh-worker.ts` `SharedWorker`) remains in TypeScript as static UI assets embedded/served by the Rust web server — keeping non-Rust code strictly isolated to browser presentation UI.
- **Direct In-Process `napi-rs` JS/TS Host-Plugin Entrypoints (Not MCP-Only, No Install-Time Stdio Shim):**
  - Add pure-Rust `bindings/agent-comms-napi` (`napi-rs`) inside the `agent-comms` workspace to generate the unscoped **`agent-comms`** npm package exposing native in-process JS/TS-compatible plugin entrypoints directly loadable by Pi and OpenCode without spawning CLI subprocesses or requiring MCP-only integration:
    - **Pi Extension Entrypoint (`default` export `ExtensionAPI` factory):** Matches `src/bridges/pi/extension.ts` (`export default function (pi: ExtensionAPI)`) bridging `pi.registerTool`, `pi.on`, `pi.sendMessage`, `uiCtx.setStatus`, and `uiCtx.notify` via `napi::threadsafe_function::ThreadsafeFunction` callbacks cleanly to the in-process Rust TCP/mesh actor.
    - **OpenCode Plugin Entrypoint (`AgentCommsPlugin`):** Matches `src/bridges/opencode/plugin.ts` (`export const AgentCommsPlugin`) returning live callbacks bridging `client.tui.appendPrompt`, `submitPrompt`, `session.prompt`, and session lifecycle events directly in-process.
    - **Isomorphic Protocol Subpath (`"./protocol"`):** Pure-Rust `wasm-bindgen` + `tsify` + `wasm-npm` bundle exporting zero-I/O mesh envelope & `agent_session_id` pointer parsing/formatting cleanly across browser (including `web/frontend/`), `workerd`, Deno, Bun, and Node.
    - **Strict In-Process Host Safety Contract (Node 22+ & Bun):** `bindings/agent-comms-napi` and linked Rust crates **must** install zero `ctrlc` or OS signal handlers, perform zero `std::process::exit` / `abort` calls, catch all Rust panics across `napi` boundaries into typed JS `Error`s, and run background tokio mesh tasks on an isolated non-blocking runtime cleanly torn down on plugin `dispose` without keeping the host event loop pinned.
- **Extension, Handoff Pointers & Secret Scrubbing Contract:**
  - Define `x-agent-comms.agent-session-ext.json` binding `RoomMessage`, `DmMessage`, `DeliveryEvent` (`Direct` / `Relayed` / `Queued` across `SentRoomMessage` / `SentDm`), peer SEC1 `deviceId`/certificate fingerprints, and petnames cleanly onto `InterAgentMessageEntry` (`kind: "inter_agent_message"`), `EntryOrigin.extra_fields`/`annotations`, and `harness_state["x-agent-comms"]`.
  - Extend `IdentitySlot` and peer/DM envelopes with optional `agent_session_id` and `stream_id` fields for read-only `session_handoff` MCP recall, and publish a pluggable **`RedactionRule` pattern bundle** (connection codes, invite strings, passphrases) loaded into `Engine::builder()` without coupling `agent-session-core` to downstream `N07`.

### 3.6 `ExaDev/agent-shim` (100% Pure Rust + Multi-Identity Contract + Canonical Schema URLs)

- **100% Pure-Rust Consolidation:**
  - Consolidate remaining TypeScript/Node shim wrappers (`src/agents/read.ts`, `scripts/stamp-schema-ids.mts`, `scripts/gen-schema*.ts`, npm scripts) completely into the existing pure-Rust workspace (`crates/{agent-shim,agent-shim-core,agent-shim-host,agent-shim-os}`, `bindings/agent-shim-wasm`, `tests/agent-shim-conformance`, `xtask` under `unsafe_code = "forbid"`), with `cargo-dist` distributing prebuilt binaries and `wasm-npm` generating the `"./wasm"` browser/edge helpers while preserving CLI aliases `bin: { "agent-shim", "claude-use" }`.
- **Canonical Schema URLs & SchemaStore:**
  - Update `rust/crates/agent-shim-core/src/config_schemas.rs::published_text` schema `$id` prefix from `https://github.com/ExaDev/agent-shim/schema/...` to **`https://raw.githubusercontent.com/ExaDev/agent-shim/main/schema/<Name>.schema.json`** across all 14 Rust-defined schemas (`PortableConfig.schema.json`, `GlobalConfig.schema.json`, `Identity.schema.json`, plus 11 siblings), AND migrate the remaining 8 currently TS-generated schemas (`AgentTree.schema.json`, `MergedAgentTree.schema.json`, `PoolPickReport.schema.json`, `ResetSchedule.schema.json`, `RouteOverrides.schema.json`, `StatuslineLayer.schema.json`, `UsageRecord.schema.json`, `UsageSnapshot.schema.json`) into `agent-shim-core` / `xtask schema` so all 22 schemas emit canonical raw GitHub URLs under CI's `git diff --exit-code schema/` freshness check.
- **Identity & Transcript Contract Sharing:**
  - Guarantee Keychain path immutability (`~/.agent-shim/identities/<id>`, `~/.claude-use`) and farm symlink discovery rules in `agent-session-store`.
  - Expose optional `AGENT_SHIM_IDENTITY_ID`, `CLAUDE_CONFIG_DIR`, and `CLAUDE_CODE_TASK_LIST_ID` hints cleanly to `agent-session-adapters`.
  - Refactor duplicated Claude transcript parsing (`agent-shim-core/src/{reader,session,session_format}.rs`) to depend directly via Cargo on `agent-session` (`default-features = false` in `agent-shim-core`/`agent-shim-wasm`; `native` in `agent-shim-host`/`agent-shim`), keeping `bridge-session` (`cse_` Remote Control join) extensions cleanly layered on top.

### 3.7 `SchemaStore/schemastore` (via `Mearman/schemastore` Fork)

All SchemaStore updates execute strictly **after** upstream repositories merge their standardized raw schema URLs to `main` (so SchemaStore's live URL fetch & coverage checks succeed):

| Alphabetical Entry Name | Upstream URL (`raw.githubusercontent.com/.../main/...`) | Specific `fileMatch` Globs | Action |
| :--- | :--- | :--- | :--- |
| **`Agent Permission Policy`** | `https://raw.githubusercontent.com/ExaDev/agent-permissions/main/agent-permissions.schema.json` | `["**/.agents/permissions.json", "**/.agents/permissions.local.json"]` | **Update** existing entry (`Mearman` $\to$ `ExaDev`, preserving Draft-07) |
| **`Agent Session`** | `https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session.schema.json` | `["*.agent-session.json"]` | **Add** in alphabetical order |
| **`Agent Session Extension Manifest`** | `https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-extension.schema.json` | `["*.agent-session-ext.json"]` | **Add** in alphabetical order (verify cross-file `agent-session.schema.json` `$ref`) |
| **`agent-shim Configuration`** | `https://raw.githubusercontent.com/ExaDev/agent-shim/main/schema/PortableConfig.schema.json` | `["**/.agent-shim.json", "**/.agent-shim.local.json", "**/.claude-use.json", "**/.claude-use.local.json"]` | **Add** in alphabetical order (optionally paired with `GlobalConfig.schema.json` at `**/.agent-shim/config.json` and `Identity.schema.json` at `**/.agent-shim/identities/*/identity.json`) |
| **`Crossmap Crosswalk`** | `https://raw.githubusercontent.com/ExaDev/crossmap/main/schemas/crossmap.schema.json` | `["*.crosswalk.json", "*.crossmap.json"]` | **Add** in alphabetical order (verify chained `trilean` `$ref` / bundled snapshot fallback) |
| **`hookloom Registry`** | `https://raw.githubusercontent.com/Mearman/hookloom/main/schemas/registry.schema.json` | `["**/hookloom/registry.json"]` | **Add** in alphabetical order |

*Excluded from `catalog.json` auto-matching:* `trilean.schema.json` (`https://raw.githubusercontent.com/ExaDev/trilean/main/schemas/trilean.schema.json` — embeddable library sub-schema lacking standalone root `"$schema"`) and `agent-session-stream.schema.json` (`https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-stream.schema.json` — multi-record JSONL stream schema incompatible with single-object JSON IDE validators). Both **`Crossmap Crosswalk`** (`trilean.schema.json` `$ref`) and **`Agent Session Extension Manifest`** (`agent-session.schema.json#/$defs/HarnessExtensionManifest` `$ref`) verify live `$ref` resolution under `node ./cli.js check` and use `xtask`-verified self-contained bundled catalog snapshots if SchemaStore CI requires offline single-file resolution.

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
    N02["N02: trilean Pure-Rust + wasm-npm + PyPI SDKs"]
    N03["N03: agent-shim Identity + 22 Raw Schemas"]

    N04["N04: crossmap Pure-Rust + wasm-npm + PyPI SDKs"]
    N05["N05: agent-session Schema and IR Core Crates"]
    N06["N06: agent-permissions Taxonomy + Core Scaffold"]
    N07["N07: agent-comms Envelopes + Protocol + Redact Rules"]
    N08["N08: hookloom Rust xtask Schema + x-hookloom"]

    N09["N09: agent-session Mapper Crate"]
    N10["N10: agent-session Store, Ports, Backups, Recovery"]
    N11["N11: SchemaStore Fork PR and CI Checks"]

    N12["N12: Sans-I/O Codecs: Codex, Claude, Pi"]
    N13["N13: Sans-I/O Codecs: AGY, T3, Strix, Kilo"]

    N14["N14: Native Adapters: Codex, Claude, Pi"]
    N15["N15: Native Adapters: AGY, T3, Strix, Kilo"]
    N16["N16: bindings/agent-session-wasm Tier-1 + wasm-npm"]

    N17["N17: agent-session-sync Ledger and Orchestrator"]
    N18["N18: agent-session-mcp Stdio + Embeddable Server"]

    N19["N19: agent-session Public Rust Facade Library"]

    N20["N20: agent-session-tui Over Public Facade"]
    N21["N21: @exadev/agent-session + napi + abi3-py311"]
    N22["N22: agent-permissions Pure-Rust + Isomorphic WASM"]
    N23["N23: agent-shim Pure-Rust Consolidation + Core Sync"]
    N24["N24: hookloom Pure-Rust Rewrite + _sync-worker"]
    N25["N25: agent-comms Mesh + napi-rs Host Plugins + SPA"]

    N26["N26: agent-session-cli Thin Unified Binary Shell"]
    N27["N27: Cross-Repo E2E, publint/attw, Host, Fault Tests"]
    N28["N28: Pure-Rust Multi-Channel Release + Final CI"]

    N01 --> N05
    N01 --> N06
    N01 --> N07
    N01 --> N08
    N01 --> N11

    N02 --> N04
    N02 --> N06

    N03 --> N10
    N03 --> N11
    N03 --> N23

    N04 --> N09
    N04 --> N11

    N05 --> N09
    N05 --> N10
    N05 --> N16

    N06 --> N11
    N06 --> N22

    N07 --> N25

    N08 --> N11
    N08 --> N24

    N09 --> N12
    N09 --> N13
    N09 --> N16

    N10 --> N14
    N10 --> N15

    N11 --> N28

    N12 --> N14
    N12 --> N16

    N13 --> N15
    N13 --> N16

    N14 --> N17
    N14 --> N18
    N15 --> N17
    N15 --> N18

    N16 --> N21
    N16 --> N27

    N17 --> N19
    N18 --> N19

    N19 --> N20
    N19 --> N21
    N19 --> N22
    N19 --> N23
    N19 --> N24
    N19 --> N25
    N19 --> N26

    N20 --> N26

    N21 --> N27
    N22 --> N27
    N23 --> N27
    N24 --> N27
    N25 --> N27
    N26 --> N27

    N27 --> N28
```

### 4.2 Authoritative Tabular Implementation DAG

| ID | Wave | Repo | Deliverable | Depends On | Key Contract / Output | Verification Gate |
| :--- | :---: | :--- | :--- | :--- | :--- | :--- |
| `N01` | 0 | `ExaDev/agent-session` | Publish v1.0.0 core, stream, extension schemas and `x-cursor` suite on `main` | `none` | Authoritative Draft 2020-12 schemas (`spec_version: "1.0.0"`) | `check_schema`, 16 entries, 7 blocks, 32 negative cases pass |
| `N02` | 0 | `ExaDev/trilean` | Pure-Rust consolidation (`trilean-eval`, `trilean-py` `abi3-py311`), isomorphic npm `trilean` via `wasm-npm`, glob/array ops, raw schema URL | `none` | `trilean-eval`, `trilean-json-shape`, PyPI `.pyi`/wheels, raw `$id`, tag pin | `cargo test`, conformance corpus, `publint`/`attw`/PyO3 builds, `git diff --exit-code schemas/` |
| `N03` | 0 | `ExaDev/agent-shim` | Multi-identity/symlink env contract + raw GitHub schema `$id` across all 22 schemas in `config_schemas.rs` & `xtask` | `none` | `CLAUDE_CONFIG_DIR`/`AGENT_SHIM_ROOT` contract; 22 raw `$id`s | `cargo test`, `xtask schema` diff guard, CI green on `main` |
| `N04` | 1 | `ExaDev/crossmap` | Pure-Rust consolidation (`crossmap`, `bindings/crossmap-py` `crosswalk-codec` `abi3-py311`), isomorphic npm `crossmap` via `wasm-npm`, residue/union/tree/codec ops, raw URL + `trilean` `$ref` | `N02` | Extended `crossmap` crate, PyPI `crosswalk-codec` `.pyi`/wheels, `schemas/crossmap.schema.json` | `cargo test`, property round-trip, `publint`/`attw`/PyO3 builds & conformance green |
| `N05` | 1 | `ExaDev/agent-session` | `agent-session-schema` and `agent-session-core` sans-I/O crates | `N01` | IR types, `$dynamicRef` + 2-pass validator, `TunnelEnvelope`, `SyncCursor` planner, pluggable `RedactionRule` engine | `cargo test --target wasm32-unknown-unknown` & native unit/prop tests |
| `N06` | 1 | `ExaDev/agent-permissions` | Raw URL alignment + `CanonicalToolName`/`PermissionEventEntry` map + `agent-perms-core` scaffold linking `trilean` | `N01`, `N02` | Consistent raw URL, canonical taxonomy, `crates/agent-perms-core`, Draft-07 schema parity | `cargo test`, raw-URL fixture check, conformance green on `main` |
| `N07` | 1 | `ExaDev/agent-comms` | `x-agent-comms` extension manifest, `InterAgentMessageEntry`, `"./protocol"` spec & `RedactionRule` pattern bundle | `N01` | `x-agent-comms.agent-session-ext.json`, handoff, mesh protocol & secret-pattern specs | `x-agent-comms` validated against `agent-session-extension.schema.json` |
| `N08` | 1 | `Mearman/hookloom` | Rust `xtask` schema emitter for `schemas/registry.schema.json` (raw `$id`) + `x-hookloom` extension manifest | `N01` | `schemas/registry.schema.json`, `x-hookloom.agent-session-ext.json` | `cargo test` + `git diff --exit-code schemas/` green on `main` |
| `N09` | 2 | `ExaDev/agent-session` | `agent-session-mapper` crate wiring `crossmap` + `trilean` + extension manifests | `N04`, `N05` | `HarnessExtensionManifest.declarative_mappings` & `trilean` filter eval | Bidirectional `x-cursor` crosswalk & predicate unit/conformance tests |
| `N10` | 2 | `ExaDev/agent-session` | `agent-session-store` native crate (atomic I/O, locks, SQLite/WAL, dirty-journal crash gate, `BackupRetentionPolicy`, injectable port traits) | `N03`, `N05` | `StoragePort`, `LockBackupPort`, `IdentityPort`, `ClockPort`, `BackupRetentionPolicy`, `max_decompressed_bytes` | Crash/dirty-journal/retention fault-injection & symlink tests |
| `N11` | 2 | `SchemaStore/schemastore` | Fork PR updating `Agent Permission Policy` & adding `Agent Session`, ext, `Crossmap`, `hookloom`, `agent-shim` | `N01`, `N03`, `N04`, `N06`, `N08` | Alphabetical `src/api/json/catalog.json` entries, bundled `$ref` check & fixtures | `prettier`, `typecheck`, `eslint`, `node ./cli.js check`, `node ./cli.js coverage` |
| `N12` | 3 | `ExaDev/agent-session` | `agent-session-codecs` sans-I/O JSONL/tree/DAG codecs (Codex, Claude Code, Pi) | `N09` | Pure memory codecs + Claude fragment dedupe & Codex `codex_ui_mirror` | Byte-exact fixture round-trips & `wasm32` build check |
| `N13` | 3 | `ExaDev/agent-session` | `agent-session-codecs` sans-I/O DB-row & Protobuf wire-level AST codecs (AGY, T3 Code, Strix, Kilo) | `N09` | Pure codecs preserving raw wire bytes (omitted defaults & unknown fields) & V1/V2 rows | Byte-exact fixture round-trips & `wasm32` build check |
| `N14` | 4 | `ExaDev/agent-session` | `agent-session-adapters` native adapters + `CustomAdapter` support (Codex `.jsonl.zst`, Claude, Pi) | `N10`, `N12` | Live discovery + read/write adapters on OS files | Real fixture tree round-trip + `.superseded-`/`.orphaned-` exclusion tests |
| `N15` | 4 | `ExaDev/agent-session` | `agent-session-adapters` native adapters + `CustomAdapter` support (AGY, T3, Strix, Kilo) | `N10`, `N13` | Transactional DB + sidecar read/write adapters | SQLite WAL + coordinator snapshot + destructive-reset simulation tests |
| `N16` | 4 | `ExaDev/agent-session` | `bindings/agent-session-wasm` linking Tier-1 sans-I/O crates directly + `wasm-npm` `#init` bundle | `N05`, `N09`, `N12`, `N13` | `SessionRegistry`, `StreamDecoder`, stateless WASM functions, typed errors, `.d.ts`, `#init` | `wasm32-unknown-unknown` build, zero native-I/O deps, `.d.ts` typecheck |
| `N17` | 5 | `ExaDev/agent-session` | `agent-session-sync` Bidirectional Projection Ledger, delta orchestrator, hook fast-path, cancellation, `SyncEvent` watch stream | `N14`, `N15` | Echo-free Projection Ledger + `SyncCursor` engine, Strix epoch reset, conflict branching | Multi-harness property tests ($A \leftrightarrow B \leftrightarrow C$ idempotence & zero echo) |
| `N18` | 5 | `ExaDev/agent-session` | `agent-session-mcp` read-only-by-default stdio server & embeddable `McpRouter` crate | `N14`, `N15` | `session_list`, `session_search`, `session_read`, `session_handoff`, `McpRouter` | Stdio JSON-RPC + in-process `McpRouter` tests + redaction enforcement |
| `N19` | 6 | `ExaDev/agent-session` | `agent-session` public Rust facade library crate (`portable`/`native`/`watch`/`mcp-embed`), `#[non_exhaustive]` SemVer API | `N17`, `N18` | `PortableEngine`, `Engine`, `StreamFrameReader`, injectable ports, `#![deny(missing_docs)]` | `cargo test --no-default-features`, `--target wasm32-unknown-unknown`, `--doc`, `cargo semver-checks` |
| `N20` | 7 | `ExaDev/agent-session` | `agent-session-tui` interactive browser, tree/DAG viewer, fidelity drawer, guided confirm built strictly over `N19` | `N19` | 4-view TUI using `agent-session` public facade with background indexing & modals | Deterministic frame-buffer snapshot tests |
| `N21` | 7 | `ExaDev/agent-session` | `bindings/agent-session-napi`, `bindings/agent-session-py` (`abi3-py311`/`.pyi`), and unified `@exadev/agent-session` (`"."` via `wasm-npm` `#init`, `"./native"`, `"./wasm"`) | `N16`, `N19` | Generated isomorphic `"."`/`"./wasm"` (`wasm-npm`) + `"./native"` npm pkg & Python `abi3-py311` wheels | Node/Bun/Deno/browser/worker/bundler matrix + `publint`/`attw` + `mypy`/`pyright` `.pyi` checks |
| `N22` | 7 | `ExaDev/agent-permissions` | Pure-Rust rewrite (`agent-perms-core`, `agent-perms-cli`, `agent-perms-mcp`) + isomorphic `agent-perms` npm SDK via `wasm-npm` linking `agent-session` natively | `N06`, `N19` | Native `agent-perms` & `agent-perms-mcp` bins + generated WASM SDK + 7-harness replay | `cargo test`, multi-harness replay conformance, `publint`/`attw` & WASM smoke tests |
| `N23` | 7 | `ExaDev/agent-shim` | Consolidate pure Rust (`agent-shim`, `agent-shim-core`, `agent-shim-host`, `agent-shim-os`, `agent-shim-wasm`, `xtask`), delete TS scripts, link `agent-session` natively | `N03`, `N19` | Single-source `agent-shim` / `claude-use` bins + `./wasm` preserving `bridge-session` & Keychain isolation | `agent-shim` Rust conformance suite + `xtask lint-config` + zero-TS source check |
| `N24` | 7 | `Mearman/hookloom` | Pure-Rust rewrite (`hookloom-core`, `hookloom-cli`, `hookloom-xtask`) linking `agent-session` natively, `x-hookloom` state, self-hosted `_sync-worker` | `N08`, `N19` | Native `hookloom` binary + cross-harness `transcript`/`repeat` + `<5ms` detached `_sync-worker` | `cargo test` + mock lifecycle tests across Claude, Codex, Antigravity |
| `N25` | 7 | `ExaDev/agent-comms` | Pure-Rust mesh/web-backend linking `agent-session` natively + `bindings/agent-comms-napi` (`default` Pi `ExtensionAPI`, `AgentCommsPlugin`, `"./protocol"`) + SPA | `N07`, `N19` | `InterAgentMessageEntry`, `agent_session_id` handoffs, in-process Pi/OpenCode entrypoints, SPA assets | Rust mesh tests + Node 22/Bun host-plugin lifecycle, `publint`/`attw`, `"./protocol"` tests |
| `N26` | 8 | `ExaDev/agent-session` | `agent-session-cli` thin unified binary shell delegating to `agent-session` + `agent-session-tui` | `N19`, `N20` | `agent-session` CLI exit codes `0`–`4`, `--strict`, `--redact`, 9-error-kind mapping | Integration tests covering every verb, dry-run, and exit code |
| `N27` | 9 | `ExaDev/agent-session` | Full cross-repo E2E suite: round-trip, Rust/Python/isomorphic npm parity, `publint`/`attw`, Node/Bun host plugins, dirty-journal crash recovery, SchemaStore fixtures | `N16`, `N21`, `N22`, `N23`, `N24`, `N25`, `N26` | Unified conformance report across 7 harnesses, SDKs, host plugins & 7 source repos | 100% pass across Rust, Python `>=3.11`, `@exadev/agent-session` matrix, CLI/TUI/MCP & sibling suites |
| `N28` | 10 | `ExaDev/agent-session` | Multi-channel pure-Rust release automation (`xtask`, `cocogitto`, `release-plz`, `cargo-dist`: crates/`docs.rs`, PyPI `abi3-py311` wheels, npm packages, bins, CI green) | `N11`, `N27` | Tagged v1.0.0 crates, `abi3-py311` wheels, npm packages, bins/Homebrew/Scoop, SchemaStore PR green | All upstream CI + SchemaStore CI green; `publint`/`attw` & zero-committed-non-Rust audit |

### 4.3 Cross-Repo Contract Freeze Points

| Freeze Point | Unlocking Nodes | Locked Artifact / Contract | Parallel Downstream Waves Unlocked |
| :--- | :--- | :--- | :--- |
| **Freeze F1 (Schema & Identity Baseline)** | `N01`, `N02`, `N03` | Core/Stream/Extension Draft 2020-12 schemas; `trilean` canonical grammar, pure-Rust crates & isomorphic npm/`abi3-py311` SDKs; `agent-shim` identity/symlink/env contract | `N04` (`crossmap`), `N05` (`agent-session-core`), `N06`–`N08` (`agent-permissions`, `agent-comms`, `hookloom` extensions & schemas), `N10` (`agent-session-store`) |
| **Freeze F2 (Declarative Mapper & Catalog)** | `N04`, `N05`, `N06`, `N08`, `N09` | Extended `crossmap` pure-Rust API + SchemaStore-eligible raw URLs across all repos | `N11` (SchemaStore fork PR), `N12` & `N13` (parallel sans-I/O codec development for all 7 harnesses) |
| **Freeze F3 (Adapters & Portable WASM Bindings)** | `N14`, `N15`, `N16` | Frozen memory-only `wasm-bindgen`/`tsify` + `wasm-npm` `#init` ABI (`bindings/agent-session-wasm`) & native adapter port traits | Wave 5 (`N17` sync, `N18` read-only/embeddable MCP) and Profile A lane of `N21` |
| **Freeze F4 (Public Rust Facade Library & SemVer Contract)** | `N19` | `#[non_exhaustive]` Rust API (`Engine`, `PortableEngine`, `StreamFrameReader`, injectable ports, feature matrix, zero global signal/abort hooks) verified by `cargo semver-checks` | Entire 6-way parallel **Wave 7** (`N20` TUI over facade, `N21` isomorphic npm/napi/`abi3-py311` SDKs, `N22` `agent-permissions`, `N23` `agent-shim`, `N24` `hookloom`, `N25` `agent-comms` + host plugins) |

### 4.4 Critical Path Analysis

Computing the longest path across `N01`–`N28`:

- **8 Symmetric Critical Paths (10 hops / 11 ASAP Waves 0–10):**
  $$\text{\{N01 → N05, N02 → N04\}} \to \text{N09} \to \text{\{N12 → N14, N13 → N15\}} \to \text{\{N17, N18\}} \to \text{N19} \to \text{N20} \to \text{N26} \to \text{N27} \to \text{N28}$$
  *(Exact length: 11 sequential nodes per path — `2` Wave 0–1 origins $\times$ `2` Wave 3–4 codec/adapter tracks $\times$ `2` Wave 5 tracks [`N17`, `N18`] $\to$ `N19` [public Rust facade] $\to$ `N20` [`agent-session-tui`] $\to$ `N26` [`agent-session-cli`] $\to$ `N27` $\to$ `N28`)*
- **Structural Optimization Enabled by `ADR-09` Facade Isolation, Direct Cargo Linkage & Self-Hosted Worker Dispatch:**
  - Linking `agent-session` (`N19`) directly as a native Cargo crate across `N22` (`agent-permissions`), `N23` (`agent-shim`), `N24` (`hookloom`), and `N25` (`agent-comms`)—combined with `hookloom`'s self-hosted `_sync-worker` eliminating any runtime dependency on `agent-session-cli` (`N26`)—unlocks a **6-way parallel Wave 7** (`N20`–`N25`) immediately upon **Freeze F4 (`N19`)**, giving `N21`–`N25` a full wave of schedule slack alongside `N20` $\to$ `N26` while preserving strict 100% Cargo-to-DAG isomorphism (`N20` strictly downstream of `N19`).
  - Meanwhile, `N16` (`bindings/agent-session-wasm`) depends ONLY on Tier-1 sans-I/O crates (`N05`, `N09`, `N12`, `N13`) with **zero transitive dependency** on `N10`, `N14`, `N15`, `N17`, `N18`, `N19`, `N20`, or `N26`, guaranteeing that browser/edge `wasm-npm` artifacts cannot accidentally link native OS/filesystem/SQLite code.

---

## 5. Testing, Conformance, CI/CD & Release Strategy

1. **Cross-Language Conformance Corpus (`tests/agent-session-conformance`):**
   - Pure JSON fixtures exercised identically across native Rust (`agent-session`), Python (`agent-session` `abi3-py311` wheels), and all JS runtime targets (`@exadev/agent-session` `"."` isomorphic via `wasm-npm`, `"./wasm"`, and `"./native"`):
     - $H \to \text{IR} \to H$ byte-exact round-trip fixtures across all 7 canonical built-in harness IDs (`codex`, `claude-code`, `agy`, `pi`, `t3code`, `strix`, `kilo`) — covering Codex `.jsonl.zst` & `last_token_usage`, Claude Code streaming fragment dedupe & `CLAUDE_CODE_TASK_LIST_ID`, AGY wire-level omitted defaults & `GENERIC`-to-`tool_calls` correlation, Pi `v1`/`v2`/`v3` & `context_edit`, T3 Code CQRS rows & `_provider_threads` deduplication, Strix coordinator snapshots, and Kilo V1/V2 dual-writes.
     - Extensibility suite verifying all 7 `$dynamicAnchor` hooks, `IncompleteTail` partial EOF trailing lines, offline-only extension resolution (hard-failing any implicit network attempt or SHA-256 digest mismatch), and full `$id#/$defs/...` URI resolution.
     - $A \to \text{Hub} \to A$ `agent-session.envelope.v1` tunneling suite.
     - Property-based delta-sync invariants ($A \leftrightarrow B \leftrightarrow C$ commutativity, Bidirectional Projection Ledger echo suppression when targets mint fresh native IDs, Strix destructive compaction reset recovery, and 7-frame JSONL stream log rotation).
2. **Programmatic Library, Isomorphic npm, Python & Host-Plugin Verification Gate:**
   - **Cargo Feature Matrix & SemVer:** Verify compilation and unit tests across `--no-default-features` (`portable`), `--no-default-features --target wasm32-unknown-unknown`, default `native`, and `--all-features` (`watch`, `mcp-embed`), confirming zero `clap`/`ratatui`/`crossterm` leakage into the `agent-session` library graph and zero native-I/O leakage into `bindings/agent-session-wasm`, running `cargo test --doc`, `#![deny(missing_docs)]`, and `cargo semver-checks`.
   - **Unified Isomorphic npm Package Matrix (`@exadev/agent-session`, `trilean`, `crossmap`, `agent-perms`, `agent-shim`, `agent-comms/protocol`):** Run **`publint`** and **`@arethetypeswrong/cli` (`attw`)** on every generated npm tarball, verify `wasm-npm` `#init` loading across **Node 22+ (ESM & CJS, synchronous `atob`/`initSync`), Bun, Deno, headless browser/WebWorker (`import.meta.url`), Cloudflare `workerd` edge checks, and bundlers (`webpack`, `esbuild`, `vite`)**, asserting zero `node:*` built-in imports on `"."` / `"./wasm"` graphs while verifying `"./native"` `.node` prebuilds on Node 22+ and Bun.
   - **Python `PyO3` / `maturin` `abi3-py311` Gate:** Build `abi3-py311` wheels (`requires-python = ">=3.11"` for `agent-session`, `trilean`, `crosswalk-codec`), verify `pyo3-stub-gen` `.pyi` + `py.typed` strict type-checking (`mypy`/`pyright`), test concurrent execution with GIL release, and confirm typed `ErrorKind` exceptions with zero committed `.py` runtime files.
   - **In-Process Host-Plugin Lifecycle Gate (`agent-comms-napi`):** Load `default` (`ExtensionAPI`) and `AgentCommsPlugin` natively inside both **Node 22+ and Bun**, exercising `ThreadsafeFunction` UI/session callbacks (`sendMessage`, `setStatus`, `notify`, `appendPrompt`, `submitPrompt`), verifying clean tokio actor shutdown on `dispose` without event-loop hangs, and proving zero host signal-handler interference, zero `process::exit`/`abort`, and panic-to-JS-`Error` recovery.
   - **Deterministic Port Injection, Recovery & Retention Bounds:** Exercise `EngineBuilder` using in-memory `StoragePort`/`LockBackupPort`/`IdentityPort`/`ClockPort` + custom `CustomAdapter` mocks, verify `StreamFrameReader` and WASM `StreamDecoder` chunked EOF handling and `max_decompressed_bytes` enforcement, test dirty-journal crash-recovery refusal (`IntegrityMismatchError` when an unfinalized `snapshotted` journal exists), verify `BackupRetentionPolicy` pruning rules, and validate `<5ms` detached `hookloom _sync-worker` launch within `1.5s`/`3s`/Antigravity limits.
3. **Fault-Injection & Privacy Gate:** Simulate mid-commit crashes, locked SQLite WAL DBs, and symlink loops to prove atomic rollback preserves exact SHA-256 byte identity; fuzz the redactor against API keys, private keys, and pluggable `RedactionRule` patterns (`agent-comms` connection codes, invite strings, and passphrases); validate structured Rust `Error`, Python exception, WASM, and N-API error envelopes under depth/array exhaustion (`MAX_NESTING_DEPTH = 500`, `MAX_ARRAY_LENGTH = 65_536`).
4. **Repository Supply-Chain, Pure-Rust Source Audit & Release Pipeline:**
   - Run an automated **non-Rust source guard** across all 7 source repositories asserting zero hand-authored TS/JS/Python runtime/maintenance files committed in git outside explicitly allowlisted `ExaDev/agent-comms/src/bridges/user/web/{frontend/,vite.config.ts}`.
   - Preserve existing SHA-pinned third-party Actions (`@<40-char-sha> # vX`), `actionlint`, `zizmor`, dependency-age policies, `cargo deny` advisories/license checks, and Rust `xtask` schema byte-comparison checks (`git diff --exit-code schemas/`).
   - Execute pure-Rust multi-channel publishing via `xtask`, `cocogitto`, `release-plz`, and `cargo-dist`: `crates.io` + `docs.rs`, PyPI `abi3-py311` wheels (`agent-session`, `trilean`, `crosswalk-codec`), CI-generated isomorphic & `napi-rs` npm packages (`publint` + `attw` gated), standalone GitHub Release binaries + Homebrew/Scoop formulas, tag-pinned schema URLs, and SchemaStore CI gates (`prettier`, `typecheck`, `eslint`, `node ./cli.js check`, `node ./cli.js coverage`).

---

## 6. Refinement & Convergence Appendix

This implementation plan and DAG underwent fourteen structured critique-and-refinement cycles until automated DAG math checks and adversarial review produced zero remaining findings:

| Pass | Scope & Focus | Key Defects Uncovered & Resolved | Verification Outcome |
| :--- | :--- | :--- | :--- |
| **Pass 1** | Pure-Rust blueprint, cross-repo plans & baseline DAG | Defined crate tiers, pure-Rust `trilean`/`crossmap` refactors, `hookloom`/`agent-permissions`/`agent-comms`/`agent-shim` integration specs, SchemaStore catalog plan, and initial `N01`–`N26` DAG. | Diagnostic run flagged Wave-8 ordering clash (`N25 -> N26`) and missing `N02 -> N21` edge. |
| **Pass 2** | DAG soundness, WASM bounds & downstream guards | Moved `N26` downstream, added `N02 -> N21` (`trilean` WASM replay), added `agent-session-wasm` typed error envelopes and `MAX_NESTING_DEPTH = 500` / `MAX_ARRAY_LENGTH = 65_536` guards, tightened `crossmap` SchemaStore bundled fallback (`schemas/crossmap.bundled.schema.json`), enforced `<50ms` detached `hookloom` dispatch budget, added `**/.claude-use*.json` SchemaStore globs, updated critical path math, and purged historical draft project labels. | Checks 1–3 passed; Check 4 flagged omitted explicit `$dynamicAnchor` enumeration. |
| **Pass 3** | Cargo-DAG isomorphism, ASAP optimality & Cargo truth | Verified `ExaDev/trilean` `rust/Cargo.toml` (`edition = "2024"`, `rust-version = "1.99.1"`), aligned `N20` (read-only MCP) directly to `N14`/`N15` (without `N17`), aligned `N18` (CLI binary) to `N17`/`N19`/`N20`, scheduled every node onto its exact mathematical ASAP wave (`Waves 0–10`) advancing `N20`/`N21`/`N22` into Wave 5 (`4` symmetric 11-node critical paths), enumerated all 7 `$dynamicAnchor` hooks and 7 canonical harness IDs across Sections 2 & 5, specified exact `agent-shim` SchemaStore globs, and clarified Protobuf wire-level AST codec preservation. | Upgraded DAG check (`ASAP waves`, `Cargo-DAG isomorphism`) + Checks 1, 3, and 4 all passed cleanly. |
| **Pass 4** | Cross-repo field alignment & verb precision | Tightened `crossmap` transform verb, aligned `PermissionBehavior`/`PermissionMode`/`CanonicalToolName` mappings on `PermissionEventEntry`, harmonized `agent-comms` `DeliveryEvent` statuses (`Direct`/`Relayed`/`Queued` across `SentRoomMessage`/`SentDm`) and `EntryOrigin.extra_fields` / `annotations` provenance, added explicit raw URLs in Section 3.7 note, and aligned `N13` Protobuf wire-level AST naming. | Zero discrepancies across schemas, sibling contracts, or Cargo crate graph. |
| **Pass 5** | Adversarial zero-findings gate (v1 baseline) | Re-ran complete adversarial review, DAG cycle/ASAP/isomorphism verification (`26` nodes, `53` edges, `8/8` repos, sans-I/O `N16` purity, SchemaStore `N11` ordering, `100%` Mermaid-to-Table parity), Mermaid syntax validation, cross-document schema consistency, zero-runtime-code verification, and relative link checks. | Converged v1 baseline: 0 findings remaining. |
| **Pass 6** | Programmatic facade crate, WASM SDK & DAG `N01`–`N27` | Added `rust/crates/agent-session/` facade crate (`portable`/`native`/`watch`/`mcp-embed`), Section 2.1 public Rust API & SemVer governance (`#![deny(missing_docs)]`, `#[non_exhaustive]`, `cargo semver-checks`, sync-by-default with `tokio` strictly behind `mcp-embed`, `ResourceLimits`, 7 `SyncEvent` variants), full generated WASM SDK (`SessionRegistry`, `StreamDecoder`, `.d.ts` via `wasm-bindgen`/`tsify`), `rust/Cargo.toml` workspace layout alignment, injectable store ports & `CustomAdapter`, embeddable `McpRouter`, thin CLI shell (`N24`), expanded `N01`–`N27` DAG (`54` edges, ASAP Waves `0–10`, Freeze `F4`, `12` critical paths), and Section 5 feature-matrix/doctest/port-injection gates. | Hardened Check 2 (`27` nodes, `54` edges, `12` critical paths, `N16`/`N18`/`N21`/`N24` Cargo isomorphism) & Check 4 passed. |
| **Pass 7** | CLI/SDK/hookloom parity & diagnostics traceability | Added `diagnose_environment` (`HealthReport`) and `dry_run` options across Section 2.1 matching CLI `doctor` and TUI modal workflows; aligned Section 3.3 (`hookloom` `SessionRegistry` reuse) and Section 3.4 (`agent-session-wasm` SDK terminology). | Updated Check 4 cross-doc traceability gate passed cleanly. |
| **Pass 8** | Adversarial zero-findings gate (library release) | Verified 1-to-1 symbol parity with `ARCHITECTURE.md`, heading hierarchy, DAG acyclicity/ASAP optimality/Cargo isomorphism, Mermaid syntax, zero runtime code files, and relative link integrity. | Converged library baseline: 0 findings remaining. |
| **Pass 9** | 7-repo pure-Rust standardization, isomorphic SDKs & DAG `N01`–`N28` | Established zero hand-written non-Rust source across all 7 source repos (sole scoped TS exception: `ExaDev/agent-comms/src/bridges/user/web/frontend`), switched internal sibling repos to direct Cargo linkage, unified isomorphic `@exadev/agent-session` (`"."`/`"./native"`/`"./wasm"`) + isomorphic `@exadev/trilean`, `@exadev/crossmap`, `agent-perms`, and `@exadev/agent-comms/protocol`, added CI-generated `PyO3`/`maturin` `abi3` wheels + `.pyi` stubs and `bindings/agent-comms-napi` (`piExtension`/`default`, `AgentCommsPlugin`), and compressed DAG to `N01`–`N28` (`53` edges, ASAP Waves `0–9`, `52` symmetric critical paths). | Hardened Check 2 (`28` nodes, `53` edges, `52` critical paths) & Check 4 passed. |
| **Pass 10** | Phrase precision, binding contracts & multi-runtime parity | Replaced vague phrasing in Section 3.3 (`hookloom` canonical `session.id` state preservation), aligned Section 2 `bindings/` tree and table contracts with unified `@exadev/agent-session` conditional exports, GIL release, and host signal/abort isolation, and expanded Section 5 multi-runtime + host-plugin gates. | Adversarial audit returned 0 findings across vague verbs, KaTeX, and links. |
| **Pass 11** | Adversarial zero-findings gate (pure-ecosystem & isomorphic release) | Re-verified 28-node/53-edge/52-critical-path DAG acyclicity, ASAP optimality, `N16` sans-I/O isolation, `N19`–`N26` Cargo-DAG isomorphism, Check 1–4 gates, Mermaid syntax, relative links, and zero runtime source files in `ExaDev/agent-session`. | Converged pure-ecosystem baseline: 0 findings remaining. |
| **Pass 12** | Primary-source repo, crate & binding truth reconciliation | Audited every upstream repository via GitHub API and reconciled all real package/crate/entrypoint names (unscoped npm `trilean`, `crossmap`, `agent-perms`, `agent-shim`, `agent-comms`, PyPI `crosswalk-codec`, `agent-perms-mcp`, `agent-shim-host`, `agent-shim-os`, `claude-use`, `abi3-py311` + `requires-python = ">=3.11"`, Draft-07 `agent-permissions` preservation, `PermissionBehavior` $\to$ `PermissionEventEntry` mapping, all 22 `agent-shim` schemas across `config_schemas.rs` + `xtask`, `hookloom _sync-worker`, `agent-comms` `default` Pi & `AgentCommsPlugin` exports, `src/bridges/user/web/{frontend/,vite.config.ts}`), standardized on `wasm-npm` `#init` synchronous `atob`/`import.meta.url` loading on `@exadev/agent-session` `"."`, and added missing Section 6.1 methods in Section 2.1. | Eliminated every upstream naming mismatch & achieved 1-to-1 Section 6.1 parity. |
| **Pass 13** | Strict Cargo-DAG isomorphism, Projection Ledger & recovery gates | Bound `bindings/agent-session-wasm` (`N16`) directly to Tier-1 sans-I/O crates, moved `agent-session-tui` (`N20`) downstream of public facade `N19` per `ADR-09`, placed `agent-session-cli` (`N26`) at Wave 8 and Wave-7 parallel consumers (`N20`–`N25`) behind Freeze `F4` (`28` nodes, `53` edges, `11` ASAP waves `0–10`, `8` symmetric critical paths), added pluggable `RedactionRule` registry, **Bidirectional Projection Ledger**, dirty-journal crash recovery, `BackupRetentionPolicy`, cross-file `agent-session-extension.schema.json` `$ref` check, and `publint`/`@arethetypeswrong/cli` gates. | Hardened Check 2 (`8` critical paths / `11` waves / `N20`–`N26` isomorphism) & Check 4 passed. |
| **Pass 14** | Adversarial zero-findings gate (primary-source & Cargo-DAG release) | Re-verified hardened Checks 1–4 (expanded agnosticism lint, `28`-node/`53`-edge/`8`-critical-path DAG math & stale-name absence checks, Mermaid syntax, 1-to-1 operation parity), KaTeX dollar parity, vague-verb lint, relative links, and zero runtime source files in `ExaDev/agent-session`. | **Converged: 0 findings remaining.** |
