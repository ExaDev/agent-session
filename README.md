# agent-session

Canonical **JSON Schema Draft 2020-12** intermediate representation (`v1.0.0`) for lossless round-trip conversion and single-mode bidirectional delta synchronization across AI coding and security agent harnesses — **Codex**, **Claude Code**, **Antigravity (AGY)**, **Pi**, **T3 Code**, **Strix**, **Kilo**, and user-defined extensions.

---

## Schemas & File Extensions

| Artifact | File | `$id` / Schema Purpose | Recommended Glob |
| :--- | :--- | :--- | :--- |
| **Session Document** | [`schema/agent-session.schema.json`](schema/agent-session.schema.json) | Canonical session graph, entries, content blocks, `HarnessStateMap`, `TunnelEnvelope`, and extension definitions | `*.agent-session.json` |
| **Stream Frames** | [`schema/agent-session-stream.schema.json`](schema/agent-session-stream.schema.json) | Append-only JSONL frame schema (`header`, `stream`, `entry`, `artifact`, `harness_state`, `cursor`, `tunnel_envelope`) | `*.agent-session.jsonl` |
| **Extension Manifest** | [`schema/agent-session-extension.schema.json`](schema/agent-session-extension.schema.json) | Standalone schema for registering custom harnesses (`x-<slug>` / `<reverse.dns>:<slug>`), capabilities, embedded Draft 2020-12 schemas, tool aliases, and `crossmap` refs | `*.agent-session-ext.json` |

---

## Quick Usage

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

## Documentation & Examples

- **System Architecture:** [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) — implementation-agnostic architecture covering the Sans-I/O portable core, 7-harness invariants, single-mode bidirectional delta sync + Bidirectional Projection Ledger, programmatic library contracts (`Portable Sans-I/O Library` + `Native Host Library` + in-process host-plugin entrypoints), CLI/TUI/MCP surfaces, dirty-journal recovery & retention, multi-identity isolation, SchemaStore governance, and ADRs (`ADR-01`–`ADR-10`).
- **Pure-Rust & Cross-Repo Implementation Plan:** [`docs/IMPLEMENTATION_PLAN.md`](docs/IMPLEMENTATION_PLAN.md) — 100% pure-Rust architecture across all seven source repositories (sole TS exception: `ExaDev/agent-comms`'s browser web console SPA in `src/bridges/user/web/{frontend/,vite.config.ts}`), Cargo workspace (`agent-session` crate, CI-generated Python `abi3-py311` wheels + `.pyi` stubs, unified isomorphic `@exadev/agent-session` via `wasm-npm` `#init` [`"."` / `"./native"` / `"./wasm"`] and isomorphic sibling npm SDKs `trilean`/`crossmap`/`agent-perms`, `agent-comms-napi` Pi/OpenCode entrypoints, native CLI/TUI/MCP), cross-repository plans across all 8 repositories, and a Cargo-isomorphic Dependency-Ordered Implementation DAG (`N01`–`N28`).
- **Full Specification:** [`SPEC.md`](SPEC.md) — covers graph/entry/content-block modeling, lossless tunneling (`agent-session.envelope.v1`), bidirectional `SyncCursor` delta sync, the 7-harness mapping matrix, cross-provider lowering degradation codes, and `$dynamicAnchor` + `HarnessExtensionManifest` extensibility.
- **Core Examples:** [`examples/`](examples/) — validated sample sessions for all 7 built-in harnesses (`codex`, `claude-code`, `agy`, `pi`, `t3code`, `strix`, `kilo`), a multi-harness delta-sync example, and a 7-frame JSONL stream (`examples/session-stream.agent-session.jsonl`).
- **Extension Example:** [`examples/extensions/`](examples/extensions/) — complete `x-cursor` proof showing a standalone `*.agent-session-ext.json` manifest, composed `$dynamicAnchor` session/stream schemas, and validated `x-cursor` session and JSONL stream examples.
