# agent-session

[![GitHub](https://img.shields.io/badge/GitHub-181717?logo=github&logoColor=white)](https://github.com/ExaDev/agent-session) [![CI](https://img.shields.io/github/actions/workflow/status/ExaDev/agent-session/ci.yml?branch=main)](https://github.com/ExaDev/agent-session/actions) [![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)

Canonical **JSON Schema Draft 2020-12** intermediate representation (`v1.0.0`) and pure-Rust engine for **lossless round-trip conversion**, **foreign-harness hub tunneling**, and **single-mode bidirectional delta synchronization** across AI coding and security agent harnesses:

- **Codex** (`codex`) — Zstandard/plain rollout JSONL + dual channels + subagent rollouts
- **Claude Code** (`claude-code`) — streaming JSONL fragment dedupe + DAG `logicalParentUuid` + subagent transcripts
- **Antigravity / AGY** (`agy`) — Protobuf wire bytes (`.pb`/`.pbtxt`, including zero-value field fidelity) + brain/task sidecars
- **Pi** (`pi`) — multi-root session trees + `context_edit` records
- **T3 Code** (`t3code`) — SQLite CQRS event store + checkpoints
- **Strix** (`strix`) — SQLite `agents.db` with destructive-compaction epoch detection
- **Kilo** (`kilo`) — V1/V2 session dual-store bundles
- **Custom Harnesses** (`x-<slug>` / `<reverse.dns>:<slug>`) — offline `$dynamicAnchor` composition + `HarnessExtensionManifest` + [`crossmap`](https://github.com/ExaDev/crossmap)/[`trilean`](https://github.com/ExaDev/trilean) declarative mappings

Every runtime crate is written in pure Rust (Edition 2024, MSRV `1.99.1`), exposing a unified CLI, four-view TUI, read-only-by-default MCP server, and CI-generated SDKs for Rust (`PortableEngine` + `Engine`), Python (`abi3-py311`), and JavaScript/TypeScript (`@exadev/agent-session`: isomorphic WASM `"."` / `"./wasm"` + native Node/Bun `"./native"`).

---

## Schemas & File Extensions

| Artifact | File / Canonical `$id` | Purpose | Recommended Glob |
| :--- | :--- | :--- | :--- |
| **Session Document** | [`schema/agent-session.schema.json`](https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session.schema.json) | Canonical session DAG, entries, content blocks, `HarnessStateMap`, `TunnelEnvelope`, and extension definitions | `*.agent-session.json` |
| **Stream Frames** | [`schema/agent-session-stream.schema.json`](https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-stream.schema.json) | Append-only JSONL frame schema (`header`, `stream`, `entry`, `artifact`, `harness_state`, `cursor`, `tunnel_envelope`) | `*.agent-session.jsonl` |
| **Extension Manifest** | [`schema/agent-session-extension.schema.json`](https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-extension.schema.json) | Standalone schema for custom harnesses, capabilities, embedded Draft 2020-12 schemas, tool aliases, and `crossmap` refs | `*.agent-session-ext.json` |

### Quick Schema Usage

Point any `*.agent-session.json` document at the core schema (or a user-composed `$dynamicAnchor` extension schema):

```json
{
  "$schema": "https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session.schema.json",
  "spec_version": "1.0.0",
  "session": {
    "id": "as-example-01",
    "created_at": "2026-12-16T10:00:00Z",
    "workspace": { "cwd": "/workspace/project" },
    "origin": { "harness": "codex" }
  },
  "streams": [{ "id": "main", "kind": "main" }],
  "entries": []
}
```

---

## Pure-Rust Workspace Architecture

The Cargo workspace in [`rust/Cargo.toml`](rust/Cargo.toml) strictly separates **Tier-1 sans-I/O portable crates** (`--target wasm32-unknown-unknown`-clean, `#![forbid(unsafe_code)]`) from **Tier-2 host adapters, bindings, and user surfaces**:

| Workspace Member | Tier / Role |
| :--- | :--- |
| [`rust/crates/agent-session-schema`](rust/crates/agent-session-schema) | Canonical Draft 2020-12 data model, `$dynamicRef` composer, two-pass manifest validator, RFC 8785 canonical JSON, SHA-256 helpers |
| [`rust/crates/agent-session-core`](rust/crates/agent-session-core) | Sans-I/O stream decoder (`IncompleteTail`), DAG traversal, diff, handoff builder, tunnel packing (`agent-session.envelope.v1`), pluggable `Redactor`, `ProjectionLedger`, delta-sync planner |
| [`rust/crates/agent-session-mapper`](rust/crates/agent-session-mapper) | [`crossmap`](https://github.com/ExaDev/crossmap) + [`trilean`](https://github.com/ExaDev/trilean) declarative mapper, predicate filter, and custom `CodecHook` registry |
| [`rust/crates/agent-session-codecs`](rust/crates/agent-session-codecs) | Sans-I/O bidirectional codecs and canonical tool mapping matrix for all 7 built-in harnesses (JSONL, Zstd, Protobuf wire AST, normalized bundles) |
| [`rust/crates/agent-session-store`](rust/crates/agent-session-store) | Injectable I/O ports (`StoragePort`, `LockBackupPort`, `IdentityPort`, `ClockPort`), atomic writes, advisory locks, dirty-journal crash recovery, `BackupRetentionPolicy`, `agent-shim` identity resolution |
| [`rust/crates/agent-session-adapters`](rust/crates/agent-session-adapters) | Native filesystem and SQLite storage adapters for all 7 harnesses + `CustomAdapter` declarative runner |
| [`rust/crates/agent-session-sync`](rust/crates/agent-session-sync) | Single-mode bidirectional delta sync orchestrator with echo suppression, hook fast-path triggers, and destructive-compaction epoch handling |
| [`rust/crates/agent-session-mcp`](rust/crates/agent-session-mcp) | Read-only-by-default MCP JSON-RPC router & stdio server (`session_list`, `session_search`, `session_read`, `session_handoff`) with path confinement and home-prefix redaction |
| [`rust/crates/agent-session`](rust/crates/agent-session) | Public Rust library facade (`PortableEngine` + default `Engine`, opt-in `watch` and `mcp-embed` features) |
| [`rust/crates/agent-session-tui`](rust/crates/agent-session-tui) | Interactive 4-view Ratatui Terminal User Interface built strictly over the public `agent-session` facade |
| [`rust/crates/agent-session-cli`](rust/crates/agent-session-cli) | Unified `agent-session` CLI, TUI launcher, and stdio MCP binary |
| [`rust/bindings/agent-session-wasm`](rust/bindings/agent-session-wasm) | Pure-Rust `wasm-bindgen` binding for Tier-1 sans-I/O operations |
| [`rust/bindings/agent-session-napi`](rust/bindings/agent-session-napi) | Pure-Rust `napi-rs` native host addon for Profile B (`@exadev/agent-session/native`) |
| [`rust/bindings/agent-session-py`](rust/bindings/agent-session-py) | Pure-Rust `PyO3` `abi3-py311` Python extension (`agent_session` module + PEP 561 `agent_session.pyi`) |
| [`rust/xtask`](rust/xtask) | Pure-Rust automation (`npm build`, `python-stubs [--check]`, `python build`, non-Rust source `hygiene`) |

---

## CLI, TUI & Read-Only MCP Server

Run directly from source (requires Rust `>= 1.99.1`):

```sh
cargo run --manifest-path rust/Cargo.toml -p agent-session-cli -- --help
```

Or build the release binary:

```sh
cargo build --manifest-path rust/Cargo.toml --release -p agent-session-cli
# binary at rust/target/release/agent-session
```

Global flags: `--state-root <DIR>` (override ledger/lock/backup/extension state directory) and `--json` (machine-readable stdout JSON and structured stderr errors).

### Commands

| Command | Purpose |
| :--- | :--- |
| `agent-session convert --input <PATH\|-> [--from <H>] [--to <H\|canonical>]` | Convert between any native harness format and canonical IR (`--tunnel auto\|force\|disabled`, `--strict`, `--redact`, `--dry-run`, `--format pretty\|compact\|canonical`) |
| `agent-session sync ...` | Run single-mode bidirectional delta sync across bound harnesses (one-shot, hook-triggered, or watch mode) with conflict policies (`fork-branch`, `strict-linear`) and automatic backups |
| `agent-session validate <PATH>` | Offline Draft 2020-12 core, `$dynamicRef` composed, stream frame, or `HarnessExtensionManifest` validation |
| `agent-session inspect <PATH\|SESSION>` | Read-only inspection of session metadata, `agent-shim` identity roots, execution streams, sync cursors, and compaction epochs |
| `agent-session diff <LEFT> <RIGHT>` | Structural leaf diff between canonical files or live native harness stores |
| `agent-session doctor` | Audit harness roots, `agent-shim` identity isolation, extension pins, and dirty-journal recovery state (exits `3` if dirty journals exist) |
| `agent-session backup <list\|create\|verify\|prune>` | Create, inspect, checksum-verify, and retention-prune snapshot backup journals |
| `agent-session rollback <BACKUP_ID> [--force]` | Deterministically restore native files/SQLite stores from a recorded backup journal |
| `agent-session ext <validate\|inspect\|pin\|register>` | Manage offline `HarnessExtensionManifest` bundles and SHA-256 trust pins |
| `agent-session tui` | Launch the interactive 4-view Ratatui TUI (session browser, stream/DAG explorer, IR & fidelity inspector, dry-run mutation modals) |
| `agent-session mcp [--no-redact-home-paths]` | Serve the strictly read-only MCP stdio server exposing `session_list`, `session_search`, `session_read`, and `session_handoff` |

### Exit Codes

| Exit Code | Error Kinds |
| :--- | :--- |
| `0` | Success |
| `1` | `IoError`, `LockContentionDeferred` |
| `2` | `ValidationError`, `CodecError` |
| `3` | `ConflictError`, `RequiredExtensionRefusal`, `IntegrityMismatchError`, `ResourceLimitExceeded` (also returned by `doctor` on unhealthy/dirty state) |
| `4` | `StrictLosslessRefusal` (lossy lowering rejected under `--strict`) |

---

## Programmatic SDKs

### Rust (`agent-session`)

- **Profile A (`default-features = false`):** sans-I/O and `--target wasm32-unknown-unknown`-clean, exposing [`PortableEngine`](rust/crates/agent-session/src/portable.rs) and [`StreamFrameReader`](rust/crates/agent-session/src/portable.rs) without filesystem, SQLite, locking, or CLI/TUI dependencies.
- **Profile B (`native`, enabled by default; optional `watch` and `mcp-embed` features):** adds [`Engine`](rust/crates/agent-session/src/native.rs) with transactional adapters, `agent-shim` identity discovery, bidirectional delta sync, crash-safe backup/rollback journals, and embeddable [`McpRouter`](rust/crates/agent-session-mcp/src/router.rs).

```rust
use agent_session::{
    BuiltinHarness, ConvertOptions, HarnessName, PortableEngine, SchemaValidateOptions,
    SerializeFormat,
};

fn main() -> Result<(), agent_session::Error> {
    let engine = PortableEngine::new();
    let raw = include_str!("examples/codex.agent-session.json");
    let session = engine.parse_session(raw)?;
    engine.validate_session(&session, &SchemaValidateOptions::strict())?;

    let mut opts = ConvertOptions::new(HarnessName::Builtin(BuiltinHarness::ClaudeCode));
    opts.dry_run = true;
    let converted = engine.convert_session(&session, &opts)?;

    let canonical = engine.serialize_session(
        &converted.canonical_session,
        SerializeFormat::CanonicalRfc8785,
    )?;
    println!("Canonical length: {} bytes", canonical.len());
    Ok(())
}
```

### Python (`agent-session`, Python >= 3.11)

Built purely from Rust via `PyO3` (`abi3-py311`) and `maturin` with shipped PEP 561 type stubs ([`agent_session.pyi`](rust/bindings/agent-session-py/agent_session.pyi)):

```sh
# Build wheel into wheels/ and verify stub parity
cargo run --manifest-path rust/Cargo.toml -p xtask -- python build
```

```python
from agent_session import Engine, PortableEngine, json_schema_text

portable = PortableEngine()
with open("examples/codex.agent-session.json", encoding="utf-8") as f:
    session = portable.parse_session(f.read())

report = portable.validate_session(session)
converted = portable.convert_session(
    session, {"target_harness": "claude-code", "dry_run": True}
)

engine = Engine()
sessions = engine.discover_sessions()
schema = json_schema_text()
```

Exceptions inherit cleanly from `AgentSessionError` (`ValidationError`, `CodecError`, `RequiredExtensionRefusal`, `StrictLosslessRefusal`, `ConflictError`, `LockContentionDeferred`, `IoError`, `IntegrityMismatchError`, `ResourceLimitExceeded`).

### JavaScript / TypeScript (`@exadev/agent-session`)

Built purely from Rust into `dist/npm/agent-session` via `xtask`:

```sh
cargo run --manifest-path rust/Cargo.toml -p xtask -- npm build
# Pass --skip-native to stage only the isomorphic WASM bundle & schemas
```

| Subpath | Runtime Target | Surface |
| :--- | :--- | :--- |
| `@exadev/agent-session` / `@exadev/agent-session/wasm` | Node 22+, Bun, Deno, browsers, `workerd` (zero `node:*` imports via `wasm-npm` `#init`) | Tier-1 sans-I/O `validateSession`, `convertSession`, `decodeNativeTranscript`, `encodeNativeTranscript`, `planDeltaSync`, `StreamDecoder`, `SessionRegistry` |
| `@exadev/agent-session/native` | Node 22+ & Bun (`napi-rs`, dual ESM/CJS) | Full Profile B `Engine`, `StreamFrameReader`, `discoverSessions`, `diagnoseEnvironment`, `syncOnce`, `syncHookEvent`, `watchSessions`, `createBackup`, `verifyBackup`, `rollbackBackup`, `listBackups` |
| `@exadev/agent-session/schema/*.schema.json` | Static JSON Schema Draft 2020-12 files | `agent-session.schema.json`, `agent-session-stream.schema.json`, `agent-session-extension.schema.json` |

---

## Development & Verification

```sh
# Format, lint, unit/integration/doc tests across all crates and feature profiles
cargo fmt --manifest-path rust/Cargo.toml --check
cargo clippy --manifest-path rust/Cargo.toml --all-targets --all-features -- -D warnings
cargo clippy --manifest-path rust/Cargo.toml -p agent-session --no-default-features --all-targets -- -D warnings
cargo test --manifest-path rust/Cargo.toml -p agent-session --no-default-features
cargo test --manifest-path rust/Cargo.toml --workspace --all-features
cargo test --manifest-path rust/Cargo.toml --doc --workspace --all-features

# Verify Tier-1 sans-I/O crates compile cleanly to wasm32-unknown-unknown
cargo check --manifest-path rust/Cargo.toml --target wasm32-unknown-unknown \
  -p agent-session --no-default-features \
  -p agent-session-schema -p agent-session-core -p agent-session-mapper \
  -p agent-session-codecs -p agent-session-wasm

# Verify Python stub parity, pure-Rust hygiene, and cargo-deny policy
cargo run --manifest-path rust/Cargo.toml -p xtask -- python-stubs --check
cargo run --manifest-path rust/Cargo.toml -p xtask -- hygiene
cargo deny --manifest-path rust/Cargo.toml check bans licenses sources
```

---

## Documentation, Examples & Ecosystem

- **Full Specification:** [`SPEC.md`](SPEC.md) — graph/entry/content-block modeling, lossless tunneling (`agent-session.envelope.v1`), bidirectional `SyncCursor` delta sync, the 7-harness mapping matrix, cross-provider lowering degradation codes, and `$dynamicAnchor` + `HarnessExtensionManifest` extensibility.
- **System Architecture:** [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — implementation-agnostic architecture, invariants, safety/recovery state machines, library/CLI/TUI/MCP contracts, SchemaStore governance, and ADRs (`ADR-01`–`ADR-10`).
- **Implementation Plan:** [`docs/IMPLEMENTATION_PLAN.md`](docs/IMPLEMENTATION_PLAN.md) — pure-Rust Cargo workspace architecture, cross-repo contracts, and Dependency-Ordered Implementation DAG (`N01`–`N28`).
- **Core Examples:** [`examples/`](examples/) — validated sample sessions for all 7 built-in harnesses (`codex`, `claude-code`, `agy`, `pi`, `t3code`, `strix`, `kilo`), multi-harness delta-sync (`examples/multi-harness-sync.agent-session.json`), and a 7-frame JSONL stream (`examples/session-stream.agent-session.jsonl`).
- **Extension Proof:** [`examples/extensions/`](examples/extensions/) — complete `x-cursor` proof showing `x-cursor.agent-session-ext.json`, composed `$dynamicAnchor` session/stream schemas, and validated session and stream examples.

**Ecosystem integrations:**
- [`ExaDev/trilean`](https://github.com/ExaDev/trilean) — three-valued predicate evaluation powering entry/redaction filters
- [`ExaDev/crossmap`](https://github.com/ExaDev/crossmap) — bidirectional crosswalk rules for custom harness extensions
- [`ExaDev/agent-permissions`](https://github.com/ExaDev/agent-permissions) — canonical `PermissionEventEntry` & tool-pattern alignment
- [`ExaDev/agent-shim`](https://github.com/ExaDev/agent-shim) — multi-identity profile isolation (`AGENT_SHIM_IDENTITY_ID`, `CLAUDE_CONFIG_DIR`)
- [`Mearman/hookloom`](https://github.com/Mearman/hookloom) — pure-Rust cross-harness lifecycle hook dispatcher & automatic delta sync
- [`ExaDev/agent-comms`](https://github.com/ExaDev/agent-comms) — pure-Rust TCP peer mesh with `x-agent-comms` session & redaction extensions

## License

[MIT](LICENSE)
