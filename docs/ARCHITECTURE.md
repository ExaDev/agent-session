# Agent Session Architecture

- **Document Status:** Canonical System Architecture (v1.0.0)
- **Scope:** Implementation-agnostic architecture for `ExaDev/agent-session` and its cross-repository contracts with `ExaDev/trilean`, `ExaDev/crossmap`, `Mearman/hookloom`, `ExaDev/agent-permissions`, `ExaDev/agent-comms`, `ExaDev/agent-shim`, and `SchemaStore/schemastore`
- **Normative Schema Baseline:** [`../SPEC.md`](../SPEC.md), [`../schema/agent-session.schema.json`](../schema/agent-session.schema.json), [`../schema/agent-session-stream.schema.json`](../schema/agent-session-stream.schema.json), and [`../schema/agent-session-extension.schema.json`](../schema/agent-session-extension.schema.json)

---

## 1. Executive Summary & Architectural Goals

Modern AI coding and security agent harnesses store session state in incompatible topologies, storage engines, and wire encodings: append-only JSON Lines logs, multi-root trees, Directed Acyclic Graphs (DAGs), embedded relational databases, binary wire buffers, and multi-file sidecars. Moving a live workflow between harnesses—or inspecting, auditing, and feeding history into shared hooks and policy evaluators—normally forces either brittle ad-hoc converters or lossy one-way exports.

**Agent Session** (`ExaDev/agent-session`) defines an implementation-agnostic canonical Intermediate Representation (IR) in **JSON Schema Draft 2020-12** (`spec_version: "1.0.0"`) and an ecosystem architecture meeting five core goals:

1. **Same-Harness Lossless Round-Tripping ($H \to \text{IR} \to H$):** Any native session persisted by Codex, Claude Code, Antigravity (`agy`), Pi, T3 Code, Strix, or Kilo decodes into canonical IR and re-encodes back to its originating harness with zero semantic or byte-level loss, including auxiliary databases, cryptographic thinking signatures, and omitted default wire fields.
2. **Cross-Harness Hub Tunneling ($A \to \text{Hub} \to A$):** When a session routes through a tunneling-capable hub (`pi`, `kilo`, `t3code`), native structures unsupported by the hub survive verbatim inside non-context `agent-session.envelope.v1` tunnel containers so round-tripping back to $A$ remains lossless (`fidelity_report.lossless = true`, `mode = "tunneled"`).
3. **Single-Mode Bidirectional Delta Synchronization ($A \leftrightarrow B \leftrightarrow C$):** One unified state-synchronization model keeps multiple live harnesses synchronized across turn boundaries without rewriting any harness's already-emitted native history, while detecting destructive in-place history rewrites.
4. **Declarative-First User Extensibility:** Third-party harnesses and custom payloads integrate through namespaced identifiers, Draft 2020-12 `$dynamicAnchor`/`$dynamicRef` schema composition, self-describing `extensions` maps, `HarnessExtensionManifest` descriptors, and declarative reversible mappings.
5. **Library-First Multi-Surface Operation & Ecosystem Unification:** A strictly layered **Sans-I/O Portable Core** exposes a tiered **Programmatic Library (SDK)**—split cleanly into a zero-I/O Portable Sans-I/O Library and an injectable-port Native Host Library—that powers first-party CLI, TUI, and read-only-by-default MCP surfaces alongside external orchestrators, CI validators, IDE tooling, and sibling ecosystem runtimes.

---

## 2. System Context & Cross-Repository Ecosystem Architecture

`ExaDev/agent-session` acts as the canonical session data plane, programmatic library facade, and schema hub connecting declarative mapping, three-valued predicate logic, lifecycle hook orchestration, permission governance, inter-agent messaging, identity isolation, and public IDE schema discovery.

```mermaid
flowchart LR
    Harnesses["7 Native Agent Harnesses (Codex / Claude Code / AGY / Pi / T3 Code / Strix / Kilo)"]
    StoreAdapters["Agent Session Native Host Library (Profile B: Adapters, Locks, Sync, Read-Only MCP)"]
    Core["Agent Session Sans-I/O Portable Core (Profile A)"]
    ExternalCallers["Programmatic Library Callers (Orchestrators / CI / IDEs / Custom Tools)"]
    Trilean["ExaDev/trilean (3-Valued Predicate Evaluator)"]
    Crossmap["ExaDev/crossmap (Reversible Crosswalk Codec)"]
    Hookloom["Mearman/hookloom (Lifecycle Hook Dispatcher)"]
    Perms["ExaDev/agent-permissions (Permission Policy and Replay)"]
    Comms["ExaDev/agent-comms (Cross-Harness Peer Mesh and Host Plugins)"]
    Shim["ExaDev/agent-shim (Multi-Identity Launcher and Isolation)"]
    SchemaStore["SchemaStore Catalog (Public Editor Discovery)"]

    Harnesses <-->|"Native Files / Relational DBs / Wire Buffers"| StoreAdapters
    StoreAdapters <-->|"Decoded Records and Delta Cursors"| Core
    ExternalCallers <-->|"Portable Sans-I/O Library Calls (Profile A)"| Core
    ExternalCallers <-->|"Native Host Library Calls and Injectable Ports (Profile B)"| StoreAdapters
    Trilean -->|"Predicate Evaluation and Schema Definitions"| Crossmap
    Crossmap -->|"Declarative Bidirectional Field Mappings"| Core
    Trilean -->|"Search, Redaction, and Sync Gate Predicates"| Core
    Shim -->|"Identity Roots, Farm Symlinks, Profile Boundaries"| StoreAdapters
    Shim <-->|"Native Transcript Reading"| StoreAdapters
    Shim -->|"Embedded Pure Transcript Query"| Core
    Hookloom <-->|"Transcript Query and sync_hook_event"| StoreAdapters
    Hookloom -->|"Idle/Turn Triggers and x-hookloom Rules"| Core
    Perms <-->|"Cross-Harness Policy Replay"| StoreAdapters
    Perms -->|"Portable Evaluation and Canonical Tool Taxonomy"| Core
    Comms <-->|"Native Host Library and Read-Only MCP Router"| StoreAdapters
    Comms <-->|"x-agent-comms, Handoff Pointers, Secret Rules"| Core
    Core -->|"Canonical Schemas"| SchemaStore
    Crossmap -->|"Crosswalk Schema"| SchemaStore
    Hookloom -->|"Registry Schema"| SchemaStore
    Perms -->|"Permission Policy Schema"| SchemaStore
    Shim -->|"Config Schemas"| SchemaStore
```

### Cross-Repository Boundary & Contract Matrix

| Repository | Architectural Role | Data / Control Exchanged with `agent-session` | Strict Non-Goals / Boundary |
| :--- | :--- | :--- | :--- |
| **`ExaDev/agent-session`** | Canonical session IR spec; Portable Sans-I/O & Native Host programmatic library facade; thin CLI, TUI, and read-only MCP server | Exposes typed validation, codec, normalization, delta-sync, query, diff, handoff, backup, and redaction APIs plus `.agent-session.json` / `.jsonl` IR and injectable host ports | Does not execute agent prompts directly, leak CLI/TUI runtime deps to library callers, or replace harness runtimes |
| **`ExaDev/trilean`** | Three-valued (`true`, `false`, `indeterminate`) predicate and expression engine | Evaluates `crossmap` conditional gates (`when`), session/entry search filters, redaction guards, and sync eligibility rules | Embeddable predicate grammar only; does not store sessions |
| **`ExaDev/crossmap`** | Reversible declarative JSON-to-JSON crosswalk transformation codec | Maps extension `HarnessExtensionManifest.declarative_mappings` and declarative record subsets (`encode` / `decode` + residue capture) | Does not perform native filesystem, relational DB, or locking I/O |
| **`Mearman/hookloom`** | Unified multi-harness lifecycle hook registry and dispatcher | Executes cross-harness transcript queries and fast-path `sync_hook_event` calls directly in-process via the embedded Native Host Library; persists `x-hookloom` repeat/pressure state keyed by canonical `session.id` | Remains the hook router; obeys per-harness timeout caps (1.5s/3s shutdown, synchronous AGY protojson) without foreign-runtime cold-start overhead |
| **`ExaDev/agent-permissions`** | Vendor-neutral tool permission policy (`allow` / `ask` / `deny` + modes) and audit replay | Supplies canonical tool/mode/decision vocabulary mapped to `PermissionEventEntry`; replays policies over any harness's normalized IR via the Native Host Library | Does not mutate session transcripts during policy evaluation |
| **`ExaDev/agent-comms`** | Cross-harness peer mesh (rooms, direct messages, presence, replicated grant ledger) | Consumes the Native Host Library and embeddable read-only MCP router directly in-process across its mesh daemon, CLI, MCP bridge, and direct host-plugin entrypoints (`Pi` / `OpenCode`); mirrors traffic into `InterAgentMessageEntry` (`x-agent-comms`); shares `agent_session_id` handoffs and secret-scrub patterns | Does not store historical agent reasoning logs; ephemeral mesh secrets stay excluded; interactive browser web console SPA remains cleanly separated on the UI side of HTTP/event APIs |
| **`ExaDev/agent-shim`** | Multi-identity Claude/agent launcher, Keychain/profile isolator, and farm manager | Exposes isolated identity roots, legacy path constraints, shared symlink rules, and env injection (`CLAUDE_CODE_TASK_LIST_ID`); consumes canonical agent/tree readers | Owned identity root directories never move after creation |
| **`SchemaStore/schemastore`** | Public catalog indexing editor validation schemas | Indexes self-hosted raw repository URLs for `agent-session`, `crossmap`, `hookloom`, `agent-permissions`, and `agent-shim` | Holds only catalog metadata and globs; all schema authority stays in upstream repositories |

---

## 3. Canonical Domain Model & Mathematical Invariants

### 3.1 Multi-Topology Graph, Stream, Entry, and Content Model

The canonical domain model captures linear sequences, multi-root branching trees, git-like DAGs with compaction discontinuity pointers, and hierarchical multi-agent orchestration graphs inside a single typed structure:

- **Top-Level Container (`AgentSession`):**
  - Required: `spec_version` (`"1.0.0"`), `session` (`SessionMetadata`), `streams` (`ExecutionStream[]`, minimum 1), `entries` (`SessionEntry[]`).
  - Optional: `$schema`, `extensions` (`ExtensionDeclarationMap`), `artifacts` (`ExternalArtifact[]`), `harness_state` (`HarnessStateMap`), `fidelity_report` (`FidelityReport`).
- **Execution Streams (`ExecutionStream[]`):** Represent the `main` thread plus any `subagent`, `workflow_agent`, `fork_branch`, or `orchestration_node`. Streams track `parent_stream_id`, `spawned_by_entry_id`, `spawned_by_tool_call_id`, `depth`, `role`, `nickname`, `agent_path`, normalized execution `status`, `wait_kind` (`user`, `agents`, `stalled`), `active_leaf_id`, and `fork_lineage` (`forked_from_stream_id`, `forked_from_entry_id`, `forked_from_seq_exclusive`, `history_base_ref`).
- **Entry Envelope & 16 Canonical Variants (`SessionEntry`):** All variants compose `EntryBase` (`id`, `stream_id`, non-negative monotonic `seq`, nullable `parent_id`, nullable `logical_parent_id`, strict RFC 3339 `timestamp`, nullable `completed_at`, `kind`, `origin`, optional `annotations`) under closed validation (`unevaluatedProperties: false`). The 16 variants partition timeline semantics into: `system_context`, `user_message`, `assistant_message`, `tool_execution`, `compaction`, `branch_summary`, `context_edit`, `model_change`, `usage_event`, `permission_event`, `checkpoint`, `plan`, `inter_agent_message`, `annotation`, `system_event`, and `custom`.
- **Content Units (`ContentBlock`, 7 Variants):** Ordered message and execution payloads composed from `text`, `reasoning`, `tool_call`, `tool_result`, `media`, `file_ref`, and `provider_opaque`.
- **Append-Only Stream Framing (`agent-session-stream.schema.json`):** For incremental persistence, tailing, and inter-process streaming, documents decompose cleanly into 7 self-contained JSON Lines frames (`header`, `stream`, `entry`, `artifact`, `harness_state`, `cursor`, `tunnel_envelope`) sharing schema definitions with the document schema as the single source of truth.

### 3.2 Seven-Harness Structural & Semantic Capability Matrix

Every adapter implementation MUST account for the exact persistence layout, topology, identity, and edge quirks of the seven built-in harnesses:

| Harness | Persistence Model | Graph & Ordering | System / Compaction / Permissions | Critical Fidelity & Edge Quirks |
| :--- | :--- | :--- | :--- | :--- |
| **`codex`** | `rollout-*.jsonl` (or cold `.jsonl.zst` archive) + `state_5.sqlite` + `thread_history_1.sqlite` + `session_index.jsonl` | Linear `ordinal` per rollout; `forked_from_ordinal_exclusive`; separate subagent rollouts with `agent_path` | `session_meta.base_instructions` & `dynamic_tools`; `compacted.replacement_history`; `turn_context.approval_policy` | **Dual-channel emission:** pairs `response_item` + `event_msg` (`codex_ui_mirror` annotation prevents double counting); per-turn usage MUST read `last_token_usage` (never cumulative `total_token_usage`); `session_index.jsonl` & `thread_history_1.sqlite` supply archive/thread-title metadata; compressed `.jsonl.zst` archives remain read-only unless explicitly unarchived under lock; revert creates distinct `rollout_id` |
| **`claude-code`** | `projects/<slug>/<uuid>.jsonl` + `sessions-index.json` + `history.jsonl` + Desktop `local_*.json` + `subagents/` + `workflows/` + `tasks/{session-<first8>,<session-id>,<team>}/` + `teams/<team>/inboxes/*.json` + `jobs/<id>/state.json` + `file-history/` | Arbitrary DAG (`uuid` / `parentUuid`) with `logicalParentUuid` bridging compaction resets | `prompt_snapshot` & `deferred_tools_record`; `system:compact_boundary` + `isCompactSummary`; `permission-mode` | **Streaming fragment deduplication:** `assistant` records emitted incrementally MUST dedupe by `message.id` retaining final line-order fragment semantically while archiving all lines in `raw_line_archive` for byte round-trip; `projects` may be a symlink (must follow); `<id>.superseded-*` and `<id>.orphaned-*` are excluded from active discovery; `history.jsonl` and `local_*.json` correlate global/Desktop titles; `CLAUDE_CODE_TASK_LIST_ID` overrides task directory resolution |
| **`agy`** | `conversations/<uuid>.db` (binary wire steps) + `conversation_summaries.db` (+ full-text index) + `annotations/<uuid>.pbtxt` + `brain/*.md` + mirror transcripts | Linear `steps.idx` / `step_index`; child conversation DBs with `parent_conversation_id` | `gen_metadata.system_prompt`; `CHECKPOINT`; `TrajectoryPermissions` | **Wire omission hazard:** wire serialization omits scalar zero/false/empty defaults, so byte-identical round-trip requires preserving raw wire bytes in `EntryOrigin.raw_protobuf_b64` and `AgyHarnessState.raw_summary_protobuf_b64`; mirror transcripts emit `GENERIC` steps that correlate sequentially with preceding `PLANNER_RESPONSE.tool_calls` (explicitly flagging ambiguity with `LOST_TOOL_CALL_ID_LINK`) |
| **`pi`** | Self-contained `--<cwd>--/<ts>_<id>.jsonl` (`header_version` 1, 2, or 3) | Multi-root tree (`root_entry_ids[]`, `id`/`parentId`, `active_leaf_id`); `parentSession` links | Incremental `message:system` section/tool diffs; `compaction` (`firstKeptEntryId`); non-destructive `context_edit` overlays | Extension-owned `custom` (`participates_in_context: false`) and `custom_message` (`participates_in_context: true`) entries serve as native `agent-session.envelope.v1` tunnel carriers |
| **`t3code`** | Relational DB (`statev2.sqlite`): event-sourced `orchestration_v2_events` + CQRS projection tables + checkpoints/blobs | Monotonic `sequence` + `_nodes.parent_node_id`; `_subagents` + `_provider_threads` bindings | Provider-delegated configs & `context_handoffs`; `runtime_requests`; `checkpoint_diff_blobs` | Orchestrator meta-harness wrapping native providers (`codex`, `claudeCode`); full reconstruction preserves event rows, receipts, outbox, and projection tables verbatim in `T3CodeHarnessState`, while `_provider_threads` (`provider_thread_id`) deduplicates correlated native child files |
| **`strix`** | Shared `./strix_runs/<run>/.state/agents.db` + `.state/agents.json` + `run.json` + `~/.strix/approval-history/<hash>.jsonl` + reports | Row `id` per `session_id = agent_id`; `AgentCoordinator.parent_of` DAG & `wait_kinds` | Initial seeded input; **destructive in-place** `clear_session()` replacement with `<conversation-checkpoint>` | **Destructive compaction hazard:** `agents.db` shrinks/rewrites in place on compaction; direct import after an unobserved rewrite loses pre-compaction turns (`TRUNCATED_DESTRUCTIVE_COMPACTION`) unless tailed via `SyncCursor` beforehand |
| **`kilo`** | Relational DB (`kilo.db` / channel DBs) dual-writing V1 (`message`/`part`) + V2 (`session_message`/`session_input`/`session_context_epoch`) + `event` + Git `snapshot/` | V1 `time_created` / V2 `seq`; `session.parent_id` + `subtask` parts | `session_context_epoch`; `compaction` part/message; `permission` table; `session.revert` | Must track V1/V2 dual-write rows, `pending_inputs` (`steer`/`queue`), `event_sequence`, and `db_channel` cleanly; legacy pre-DB formats tagged via `legacy_source_format` |

### 3.3 Lossless Round-Trip Invariants

Let $\mathcal{E}_H(x)$ denote native encoding to harness $H$ and $\mathcal{D}_H(y)$ denote decoding from $H$ into canonical IR:

1. **Invariant I1 (Same-Harness Lossless Closure):** For every supported native harness artifact $x \in H$:
   $$\mathcal{E}_H(\mathcal{D}_H(x)) \equiv_{\text{native}} x$$
   Guaranteed by the union of three canonical carriers:
   - `EntryOrigin` (`raw`, `raw_protobuf_b64`, `extra_fields`, `native_id`, `native_type`, `native_seq`): preserves exact native record encoding, ordering keys, unmapped sibling properties, and wire bytes.
   - `HarnessStateMap` (`harness_state.<harness>`): preserves non-timeline tables, pre-deduplication archives (`claude-code.raw_line_archive`), coordinator snapshots (`strix`), V1/V2 dual-writes (`kilo`), and index rows (`codex`, `agy`, `t3code`).
   - `ExternalArtifact` (`artifacts[]`): preserves sidecar files (`brain/*.md`, `file-history/`, `vulnerabilities.json`, unified diff blobs).
2. **Invariant I2 (Hub-Tunneled Round-Trip Closure):** For source $A$ and tunneling-capable hub $M \in \{\text{pi}, \text{kilo}, \text{t3code}, \text{x-* with supports\_tunneling}\}$:
   $$\mathcal{D}_M(\mathcal{E}_M(\mathcal{D}_A(x))) \xrightarrow{\text{tunnel unpack}} \mathcal{E}_A(\cdot) \equiv_{\text{native}} x$$
   Guaranteed when $\mathcal{E}_M$ embeds a `TunnelEnvelope` (`custom_type: "agent-session.envelope.v1"`, integrity-checked via lowercase 64-hex SHA-256 `checksum_sha256`, carrying either the full gzip+base64/JSON document or compact `entry_origins[]`) inside the hub's non-LLM-visible custom storage and records `fidelity_report.mode = "tunneled"`, `lossless = true`.
3. **Invariant I3 (Explicit Cross-Harness Lowering Degradation):** Whenever source $A$ is projected to a foreign target $B \neq A$ without tunneling, or encounters target-incompatible constructs, the lowerer MUST NEVER fail silently or fabricate invalid native schemas. It MUST apply deterministic lowering rules and append typed `DegradationNotice` entries to `fidelity_report.degradations[]` (`lossless = false`, `mode = "semantic_lowered"`):
   - Foreign cryptographic reasoning (`thinking.signature`, `redacted_thinking`, `encrypted_content`) $\to$ strip cryptographic tokens, preserve `reasoning.text` where non-empty, emit `STRIPPED_CRYPTO_REASONING`.
   - Unknown or target-absent tools (e.g. specialized MCP or security tools) $\to$ fold invocation/result into structured assistant/user context block, emit `FOLDED_FOREIGN_TOOL`.
   - Trees/DAGs ($B \in \{\text{codex}, \text{agy}, \text{strix}, \text{kilo}\}$) $\to$ follow `active_leaf_id` $\to$ root path (or split branches explicitly), apply `context_edit` overlays, emit `FLATTENED_INACTIVE_BRANCH` / `DROPPED_CONTEXT_EDIT`.
   - Unsupported permissions, compaction boundaries, sidecar artifacts, or required extensions $\to$ emit `DOWNGRADED_PERMISSION_GRANT`, `APPROXIMATED_COMPACTION_BOUNDARY`, `OMITTED_SIDECAR_ARTIFACT`, or `UNMAPPED_CUSTOM_ENTRY`.

### 3.4 Single-Mode Bidirectional Delta Synchronization State Machine

Instead of maintaining a brittle "import vs. export" dichotomy, Agent Session treats all synchronization through one idempotent incremental reconciliation state machine driven by `session.sync_cursors[harness]`:

```mermaid
stateDiagram-v2
    [*] --> Idle: "Canonical IR initialized or opened"
    Idle --> AcquiringLocks: "Sync triggered (turn boundary, hook, or watcher)"
    AcquiringLocks --> DetectingReset: "Peer locks acquired and no dirty journal pending"
    AcquiringLocks --> Idle: "Unfinalized snapshotted journal found (IntegrityMismatchError)"
    AcquiringLocks --> Deferred: "Active writer lock or write-in-progress detected"
    Deferred --> Idle: "Backoff / retry scheduled"

    DetectingReset --> EpochedCompaction: "Strix row count shrank OR first row ID/hash changed"
    EpochedCompaction --> TailingPeer: "Increment compaction_epoch and append destructive_rewrite compaction"
    DetectingReset --> TailingPeer: "Monotonic prefix intact"

    TailingPeer --> PlanningDelta: "Read new peer records after cursor (byte_offset / seq)"
    PlanningDelta --> EchoFiltered: "Exclude entries recorded in Projection Ledger or matching origin index"
    EchoFiltered --> MergingCanonical: "Merge foreign turns + update ExtensionDeclarations"
    MergingCanonical --> PropagatingTargets: "Compute lowered deltas per peer where entry.origin.harness != target"
    PropagatingTargets --> AdvancingCursors: "No target mutations required (idempotent cursor advance)"
    PropagatingTargets --> PreMutationBackup: "Targets have pending appends/updates"
    PreMutationBackup --> CommittingPeers: "Snapshots captured cleanly"
    PreMutationBackup --> Idle: "Backup capture failed (no targets mutated; locks released)"
    CommittingPeers --> AdvancingCursors: "Atomic writes / DB transactions committed"
    CommittingPeers --> RolledBack: "Commit failure on any target"
    AdvancingCursors --> Idle: "SyncCursor watermarks and ledger persisted; locks released"
    RolledBack --> Idle: "Native files restored from journal; locks released"
```

Key synchronization invariants:
- **Echo-Free Ownership & Bidirectional Projection Ledger:** Every canonical entry carries `origin.harness` and `origin.native_id`. A sync pass NEVER writes entries back to a target harness whose `entry.origin.harness == target`. Because some targets mint new native IDs upon insertion (e.g. Claude Code entry identifiers), writing a lowered delta records an entry in the **Bidirectional Projection Ledger** (`(canonical_entry_id <-> (target_harness, projected_native_id, projected_content_hash))`) alongside `SyncCursor` / origin fingerprints; subsequent tailing ignores records matched in the ledger, preventing infinite echo loops across $A \leftrightarrow B \leftrightarrow C$ meshes.
- **Compaction Epoch Preservation:** For harnesses exhibiting destructive in-place compaction (`strix`), the sync cursor snapshots `(native_row_count, native_first_row_id, native_first_row_hash)`. Any non-monotonic shrink or root-row hash divergence increments `compaction_epoch` and appends a `compaction` (`trigger: "destructive_rewrite"`) record to the canonical log **without deleting pre-compaction canonical history**.
- **Conflict & Divergence Handling:** If two peer harnesses advance concurrently since their shared `last_canonical_entry_id`, their new subtrees either attach as distinct `fork_branch` streams preserving both histories deterministically (ordered by `(timestamp, origin.harness, id)`) or fail loudly under strict linear conflict policy if auto-branching is disabled.
- **Provider-Binding Deduplication:** Orchestrator meta-harnesses (`t3code`) bind native provider sessions via `ProviderBinding.provider_thread_id`. Discovery links correlated native `codex` / `claude-code` artifacts to the canonical orchestrator stream as subordinate provider channels rather than emitting duplicate turn entries.
- **Canonical Stream Compaction Lifecycle:** Long-lived `.agent-session.jsonl` streams bound disk growth strictly using the seven v1.0.0 stream frame types (`header`, `stream`, `entry`, `artifact`, `harness_state`, `cursor`, `tunnel_envelope`): once superseded cursor deltas or repeated full-state `harness_state` frames exceed a configured byte/count watermark, the engine performs atomic log rotation—materializing a canonical `.agent-session.json` snapshot (with any historical raw origins preserved in an optional `tunnel_envelope` archive) and replacing the stream atomically with a compacted log opening with `header` followed by active `stream`, folded `harness_state`, latest `cursor`, and retained active `entry` frames.

---

## 4. Sans-I/O Portable Core vs. Native Adapter Boundary

To serve programmatic library callers, CLI, TUI, MCP, and in-process embedding inside external policy/hook hosts from one single source of truth, the system enforces a strict architectural firewall between **pure state computation** and **side-effecting host/OS I/O**:

```mermaid
flowchart TB
    subgraph CoreBoundary["Portable Sans-I/O Core & Library Profile A (Zero OS / Network / DB Handles)"]
        direction LR
        SchemaVal["Schema & Two-Pass Extension Validator"]
        NormEngine["IR Graph, Tunneling, Lowering & Delta Planner"]
        DeclarativeMap["Crosswalk Mapper & Three-Valued Predicate Filter"]
        PureCodecs["Pure Wire/Record Codecs (In-Memory Bytes/Rows -> IR)"]
        QueryRedact["Transcript Query, Handoff Extraction & Redactor"]
    end

    subgraph Ports["Abstract Host Ports & Native Library Profile B"]
        StoragePort["File / Stream / Row Reader-Writer Port"]
        LockBackupPort["Advisory Lock & Backup Journal Port"]
        IdentityPort["Identity Root & Env Discovery Port"]
        ClockPort["Wall Clock & Entropy Port"]
    end

    subgraph Surfaces["Execution Hosts & Programmatic Callers"]
        NativeHost["First-Party CLI / TUI / Watch Daemon / MCP Server"]
        NativeLibHost["Programmatic Native Library Callers (Orchestrators / CI / Custom Adapters)"]
        EmbeddedHost["Portable Library Callers (Hooks / Policy Replay / Sandboxes / Plugins)"]
    end

    Ports --> CoreBoundary
    NativeHost -->|"CLI, TUI, Terminal, Stdio MCP via Host Ports"| Ports
    NativeLibHost -->|"In-Process Host API, Custom Adapters & Injectable Ports"| Ports
    EmbeddedHost -->|"In-Memory Buffers, Log Slices, Event Payloads"| CoreBoundary
```

Programmatic callers bind to one single-source core cleanly separated into two library profiles—powering native callers, sandboxed portable runtimes, generated foreign-language libraries, and in-process host-plugin entrypoints without duplicating domain logic:

- **Profile A — Portable Sans-I/O Library:** Pure deterministic in-memory execution with zero OS filesystem, process, network, clock, or database handles. Exposes JSON parsing and emission (with exact IEEE-754 double round-trip decimal parity with host JSON parsers), Draft 2020-12 & `$dynamicRef` validation, two-pass `HarnessExtensionManifest` validation, incremental stream-frame decoding (`IncompleteTail` tolerance), wire buffer encoding/decoding, Claude fragment deduplication, Codex dual-channel consolidation, tree/DAG traversal, `TunnelEnvelope` packing/unpacking, `SyncCursor` delta diff/merge planning, `ExaDev/crossmap` transformations, `ExaDev/trilean` predicate matching, secret redaction, diffing, handoff bundle building, and structured transcript queries (`userRequest`, `toolsThisTurn`, `latestToolCall`, `toolOutcomes`). Extensions and custom codecs register solely via caller-supplied `ExtensionRegistry` and `CodecHook` handles.
- **Profile B — Native Host Library (Injectable Ports):** Superset composing Profile A with OS discovery across all 7 harnesses (`agent-shim` identity roots and farm symlinks), compressed archive decompression/recompression, embedded relational database connection and transaction management, advisory file locking, temp+flush+rename atomic writes, backup/rollback journals, filesystem watch loops emitting observable `SyncEvent` streams (cleanly cancellable without installing process-global signal handlers), and optional embeddable read-only MCP routing. Callers may supply custom `StoragePort`, `LockBackupPort`, `IdentityPort`, and `ClockPort` implementations (for deterministic simulation, encrypted stores, or remote backends) alongside custom in-process harness adapters (`CustomAdapter`). Profile B also backs in-process native bindings and direct host-plugin entrypoints (`Pi` / `OpenCode`) identically.
- **Strictly Outside Every Profile Core:** Automatic implicit network resolution of third-party extensions, ambient mutable process-global registries, duplicated domain logic inside language wrappers, interactive browser SPA UIs (isolated behind HTTP/event boundaries), and coupling terminal rendering (`TUI`) or argument parsing (`CLI`) into library callers.

---

## 5. User Extensibility & Declarative Mapping Architecture

Agent Session extensibility operates at two cooperating validation tiers so extensions work both in standard static schema validators/editors and in extension-aware runtime pipelines:

### 5.1 Reserved Namespace Discipline

1. **Harness Identifiers (`ExtensionHarnessName` / `HarnessName`):** Custom harnesses MUST match either `x-<slug>` (`^x-[a-z0-9]+(?:-[a-z0-9]+)*$`) or reverse-DNS `domain:slug` (`^[a-z][a-z0-9-]*(?:\.[a-z0-9-]+)+:[a-z0-9]+(?:-[a-z0-9]+)*$`). Core built-in enum slugs and plain un-namespaced strings (like `"cursor"` or `"unknown_agent"`) remain strictly separated.
2. **Custom Tool Categories (`CanonicalToolName`):** Extension-defined canonical tools use `<extension_harness>:<snake_case_tool>` (e.g., `x-cursor:composer_apply`).
3. **Custom Degradation Codes (`DegradationCode`):** Extension-specific fidelity notices use `^X_[A-Z0-9]+(?:_[A-Z0-9]+)*$` (e.g., `X_CURSOR_COMPOSER_TAB_DROPPED`).

### 5.2 Static Single-Pass Composition (`$dynamicAnchor` / `$dynamicRef`)

Core schemas expose **seven** `$dynamicAnchor` hooks:
- In `agent-session.schema.json`: `#extHarnessName`, `#extCanonicalToolName`, `#extDegradationCode`, `#extHarnessStateMap` (via `unevaluatedProperties: false`), `#extCustomEntry` (discriminated on `custom_type`), `#extOpaqueBlock` (discriminated on `provider` + `native_type`).
- In `agent-session-stream.schema.json`: `#extStreamHarnessState` on `harness_state` frames.

Extension authors publish a lightweight composed schema referencing the core schema and overriding these anchors. Because Draft 2020-12 resolves `$dynamicRef` to the outermost dynamic scope:
- Combining multiple extensions in one document (e.g. `x-cursor` + `x-aider`) uses a small wrapper schema merging both extensions' `#ext*` anchors via `allOf` / combined value enumerations.
- **Portability Rule (`$id#/$defs/...`):** Any `$ref` appearing inside an overriding `$dynamicAnchor` subschema MUST use the overriding schema's full `$id#/$defs/...` URI rather than a relative `#/$defs/...` JSON Pointer. Draft 2020-12 validators that preserve the referenced base resource's base URI when stepping into an un-identified subresource otherwise fail relative pointer resolution.

### 5.3 Self-Describing `extensions` + `HarnessExtensionManifest` (Two-Pass Validation)

- **Document-Level `extensions` Map (`ExtensionDeclarationMap`):** Both full documents and JSONL `header` frames accept `extensions[<ext_harness>]` specifying `version`, optional `schema`, optional `manifest`, boolean `required` (default `false`), `description`, and `config`.
  - **`required: false`:** An extension-unaware consumer MAY ignore extension semantics while preserving `harness_state[<ext>]`, `CustomEntry`, and `ProviderOpaqueBlock` verbatim (or tunneling them cleanly).
  - **`required: true`:** An unaware consumer MUST refuse lossy projection unless explicitly overridden, preventing silent corruption of semantically essential extension state.
- **Standalone Manifest (`HarnessExtensionManifest` / `agent-session-extension.schema.json`):** Declares `manifest_version: "1.0.0"`, `spec_version: "1.0.0"`, `harness_id`, `storage` hints, `capabilities` (`topology`, `supports_subagents`, `supports_tunneling`, `tunnel_mechanism`, `supports_append_only_tail`, `destructive_compaction`, `supports_checkpoints`, `supports_reasoning_blocks`), embedded Draft 2020-12 sub-schemas (meta-validated against the Draft 2020-12 meta-schema for `harness_state`, `custom_entries`, `opaque_blocks`), bidirectional `tool_aliases`, `degradation_codes`, and `declarative_mappings`.
- **Two-Pass Runtime Validation:** When a document targets only the core `$id` (`agent-session.schema.json`), Pass 1 validates core invariants and extension namespaces, and Pass 2 extracts sub-schemas from resolved manifests in `extensions` to validate `harness_state[<id>]`, `CustomEntry.data`, and `ProviderOpaqueBlock.payload`.
- **Offline-Only Extension Resolution & Digest Pinning:** Validation and conversion MUST NEVER perform implicit network fetches for remote `extensions[*].schema`, `extensions[*].manifest`, `schemas.composed_session_schema_uri`, or `declarative_mappings[*].spec_uri` targets. Extension schemas resolve exclusively from compiled-in core bundles, explicitly staged local manifest files, or explicitly configured project trust roots; whenever SHA-256 integrity digests are pinned in local trust registries or `extensions[*].config`, any digest mismatch hard-fails strict verification before rule evaluation executes.

### 5.4 Hybrid Declarative Boundary (`crossmap` + `trilean`) vs. Native I/O

Declarative crosswalk specifications (`crossmap`) paired with three-valued predicate gates (`trilean`) execute deterministic record-level field alignment, enum/format codecs, lossless unmapped-field residue retention, union dispatch, and recursive nested array/tree projection once raw records are decoded into JSON shape values. Storage engine I/O (embedded relational DB queries, binary wire frames, compressed archive streams, filesystem discovery, and process locking) remains in native storage adapters.

### 5.5 Canonical Ecosystem Extensions

Two first-party extensions exercise this architecture cleanly:
- **`x-hookloom` (`Mearman/hookloom`):** Records hook execution audit trails as non-context `CustomEntry` (`custom_type: "x-hookloom.event.v1"`, capturing `hookEventName`, matched handler IDs, `decision`, `additionalContext`, and suppression/cache flags) and stores portable `repeat`, `pressure`, and `dropStalledStop` digests in `harness_state["x-hookloom"]`, preserving hook memory when a session switches harnesses.
- **`x-agent-comms` (`ExaDev/agent-comms`):** Extends `InterAgentMessageEntry` provenance and `harness_state["x-agent-comms"]` with room IDs, peer fingerprints/device IDs, petnames, delivery acknowledgements (`Direct` / `Relayed` / `Queued`), and canonical `agent_session_id` handoff pointers.

---

## 6. Surface Contracts (Programmatic Library, CLI, TUI, Read-Only-by-Default MCP)

### 6.1 Programmatic Library (SDK) Surface Contract

All interactive and headless surfaces (`CLI`, `TUI`, `MCP`), sibling ecosystem repositories, and external callers consume `agent-session` through one capability-tiered programmatic library contract cleanly split into **Profile A (Portable Sans-I/O Library)** and **Profile B (Native Host Library)** (Section 4).

#### Programmatic Capability & Operation Matrix

| Operation Group | Profile | Canonical Operations & Contracts |
| :--- | :---: | :--- |
| **Document & Schema** | A (Pure) | `parse_session`, `parse_stream_frame` (streaming line parser), `serialize_session` (compact, pretty, or canonical RFC 8785 JSON), `validate_session` (core Draft 2020-12, static `$dynamicRef`, and two-pass manifest verification), `validate_manifest`, and `compose_extension_registry` (strictly offline manifest/schema resolution with optional SHA-256 digest pinning). |
| **Codec, Conversion & Lowering** | A (Pure) / B (Native Files/DBs) | `decode_native` (bytes/rows in Profile A; paths/DBs in Profile B), `encode_native`, and `convert_session` parameterized by `ConvertOptions` (`target_harness`, `tunnel_policy`, `strict_lossless`, `required_extension_policy`, `redaction_profile`, `dry_run`) returning `(OutputArtifact, FidelityReport)`. |
| **Single-Mode Sync & Watch** | A (`plan`) / B (`apply`/`watch`) | `plan_delta_sync` computes deterministic delta actions and `SyncPlan` transitions purely in memory; `apply_sync_plan`, `sync_once` (supporting `dry_run`), and `sync_hook_event` execute transactional writes under advisory locks & backup journals; observable `watch_sessions` yields typed `SyncEvent` records (`Discovered`, `Deferred`, `CompactionEpochAdvanced`, `ConflictBranched`, `Committed`, `RolledBack`, `IncompleteTail`). |
| **Graph, Query, Diff & Handoff** | A (Pure) / B (`discover` helper) | `traverse_active_branch`, `list_streams`, `query_transcript` (`userRequest`, `toolsThisTurn`, `latestToolCall`, `toolOutcomes`), `extract_permission_events`, `filter_entries` (three-valued `ExaDev/trilean` predicates), `diff_sessions` (structural delta over streams, entries, fidelity notices, and leaves), and `build_handoff` (target-budgeted `PlanEntry`, active leaf, file deltas, and predicted `DegradationNotice[]`). |
| **Redaction, Safety & Backup** | A (`redact`) / B (Backup Journal) | `redact_session` (configurable profile scrubbing secrets, cryptographic reasoning mirrors, `agent-comms` invites, and home paths while returning a redaction summary), plus transactional `create_backup`, `verify_backup`, `rollback_backup`, and `list_backups`. |
| **Discovery, Diagnostics & Extensibility** | A (Registries) / B (Host Discovery) | `discover_sessions` (enumerates native roots, farm symlinks, and `t3code` provider-binding dedup via `IdentityPort`/`StoragePort`), `diagnose_environment` (returns structured `HealthReport` powering CLI `doctor`), plus instance-scoped `register_manifest`, `register_declarative_mapper` (`ExaDev/crossmap` specs), `register_custom_codec` (`CodecHook`), and `register_custom_adapter` (`CustomAdapter`, Profile B). |

#### Mandatory Programmatic Library Invariants

1. **Structured Typed Error Taxonomy (Zero Process Termination):** Programmatic APIs MUST NEVER exit, abort, or terminate the host process on invalid input, I/O contention, or policy refusal. All failures return discriminated error values carrying `(code, message, json_pointer_path?, recoverable)` mapped unambiguously to CLI exit codes:
   - `ValidationError`, `CodecError` $\leftrightarrow$ Exit `2` (schema/two-pass/`$dynamicRef`/namespace failure or malformed wire/input syntax)
   - `IoError` $\leftrightarrow$ Exit `1` (native file/DB read-write failure outside soft `IncompleteTail`)
   - `LockContentionDeferred` $\leftrightarrow$ `Deferred` status (`--watch` / `--hook-event`) or Exit `1` if a synchronous invocation exhausts its lock-retry budget
   - `ConflictError`, `RequiredExtensionRefusal`, `IntegrityMismatchError`, `ResourceLimitExceeded` $\leftrightarrow$ Exit `3` (concurrent linear divergence, unresolvable `required: true` extension, dirty journal/digest/`TunnelEnvelope` integrity mismatch, or resource/decompression policy cap refusal)
   - `StrictLosslessRefusal` $\leftrightarrow$ Exit `4` (`lossless == false` under strict lossless policy)
2. **Resource & Decompression Bounds:** Parsers and compressed-archive codecs enforce configurable caps (`max_nesting_depth = 500`, `max_array_length = 65_536`, `max_frame_bytes`, and `max_decompressed_bytes`) preventing hostile JSON recursion or compressed-stream memory exhaustion inside embedded hosts.
3. **Incremental Streaming:** Stream frame decoders (`parse_stream_frame` / incremental stream readers) operate line-by-line in bounded memory and surface unterminated EOF lines cleanly as soft `IncompleteTail` watermarks rather than buffering multi-gigabyte logs.
4. **Zero Process-Global State, Thread Safety, Signal Safety & Cancellation:** Profile A engines and extension registries are immutable after construction and safe for concurrent multi-threaded reads; Profile B engines isolate all configuration, injected host ports, and caches per caller instance with zero process-global mutable singletons while coordinating concurrent target mutations via per-path advisory locks. When embedded in-process inside foreign host runtimes (such as `Pi` / `OpenCode` plugin loaders or lifecycle hook dispatchers), library modules MUST NEVER install process-terminating global signal handlers, mutate process-wide environment state, or unwind uncontrolled crashes across the host boundary. Long-running sync/watch/conversion entrypoints accept cooperative cancellation signals and explicit execution deadline budgets (honoring 1.5s/3s hook shutdown caps).
5. **Backward-Compatible Evolution:** Public option objects, event streams, and error/capability enumerations follow non-breaking extensible evolution rules so additive built-in harnesses, entry variants, stream frames, or degradation codes never break existing caller code.

### 6.2 Command-Line Interface (CLI) Contract

The CLI binary acts as a thin, non-interactive shell delegating directly to the Section 6.1 Native Host Library. Every command supports deterministic machine-readable structured output alongside human summaries and strictly typed exit codes (`0` success, `1` runtime/I/O/lock-timeout error, `2` validation/schema/codec error, `3` policy/conflict/required-extension/integrity/limit refusal, `4` degradation-under-strict-lossless refusal).

| Verb | Operational Semantics & Required Guarantees |
| :--- | :--- |
| **`convert`** | Decodes source $A$ (`file`, `dir`, `db`, `stdin`) into IR and optionally encodes native target $B$ (`--to`, covering canonical IR $\leftrightarrow$ native and native $A \to B$ via IR), supporting automatic/explicit tunneling (`--tunnel`) and `--dry-run`. Emits `fidelity_report`; enforces `--strict` (exits non-zero if `lossless == false` when targeting lossless fidelity) and `--redact` for shareable exports. |
| **`sync`** | Runs single-mode bidirectional delta sync across bound harnesses using `SyncCursor`. Supports three modes: `--once` (single sweep), `--hook-event` (low-latency targeted pass triggered by `hookloom`), and `--watch` (continuous idle/file-watcher daemon). Triggers automatic pre-mutation backup on every target modification. |
| **`validate`** | Validates `.agent-session.json`, `.agent-session.jsonl`, or `.agent-session-ext.json` files against core schemas, static `$dynamicRef` composed schemas, and two-pass manifest schemas. |
| **`inspect`** | Summarizes session metadata, active identity root, execution streams/subagents, entry counts, `sync_cursors` lag, compaction epochs, and extension declarations without mutating disk state. |
| **`diff`** | Structurally compares two canonical documents or a live native harness against its canonical IR, highlighting un-synced turns, semantic degradations, and divergent branches. |
| **`doctor`** | Audits environment health across all 7 harnesses, `agent-shim` identity roots (including legacy read-only checks without relocating roots), lock files, stale backups, SchemaStore catalog consistency, and installed extensions. |
| **`backup` / `rollback`** | `backup` creates an explicit snapshot outside sync; `rollback` deterministically restores native harness files/databases from a recorded pre-mutation journal entry and verifies restored checksums. |
| **`ext`** | Validates, inspects, pins digests for, and registers local `HarnessExtensionManifest` bundles (`x-*` / reverse-DNS); explicit user-invoked `ext fetch` stages remote manifests on demand into local trust directories without any implicit network access during `validate`, `convert`, or `sync`. |

### 6.3 Terminal User Interface (TUI) Architecture

The TUI renders an interactive, read-safe-by-default inspection and control workspace over the Section 6.1 Native Host Library, structured around four synchronized views:
1. **Cross-Harness Session Browser:** Unified list grouping sessions by workspace path and `agent-shim` identity, displaying harness badges, sync freshness, subagent counts, and compaction epochs, backed by three-valued `trilean` filter predicates and incremental background indexing.
2. **Tree / DAG / Timeline Explorer:** Interactive visualization of `ExecutionStream` hierarchies alongside branching DAGs (`parent_id` / `logical_parent_id`), active leaves, `context_edit` overlays, and diff-highlighted entry provenance (`origin.harness`).
3. **Fidelity, Tunnel & Raw Inspector:** Side-by-side pane showing normalized IR alongside `EntryOrigin.raw` / `raw_protobuf_b64`, `TunnelEnvelope` presence, and every `FidelityReport.degradations[]` notice with affected entries linked inline.
4. **Guided Convert / Sync / Rollback Workflow:** Dry-run preview modal listing exact files to be written, backup paths to be created, and predicted degradations before requiring explicit user confirmation to apply mutations.

### 6.4 Model Context Protocol (MCP) Server Contract (Read-Only by Default)

The MCP server exposes cross-harness session memory as **read-only resources and tools by default** (available both standalone over standard I/O and as an embeddable library router for host orchestrators) so autonomous agents can safely recall past work or receive cross-harness handoffs without risking corruption of live session transcripts or triggering write races.

| Surface | Name | Input / URI Pattern | Returned Contract | Mutation Risk |
| :--- | :--- | :--- | :--- | :---: |
| **Resource** | Session Catalog | `agent-session://sessions` | Paginated summary index (canonical ID, title, harnesses, cwd, updated_at, streams) | None (RO) |
| **Resource** | Canonical Session | `agent-session://sessions/{id}` | Redacted-by-default canonical IR document or filtered slice | None (RO) |
| **Tool** | `session_list` | `cwd?`, `harness?`, `identity?`, `limit?`, `since?` | Filtered canonical session headers matching metadata predicates | None (RO) |
| **Tool** | `session_search` | `query`, `predicate?`, `harnesses?`, `kinds?`, `limit?` | Ranked entry excerpts with `session_id`, `stream_id`, `entry_id`, `origin.harness` | None (RO) |
| **Tool** | `session_read` | `session_id`, `stream_id?`, `from_seq?`, `limit?`, `include_reasoning_text?` | Redacted chronological/tree-ordered entries; strips raw wire blobs & secrets by default | None (RO) |
| **Tool** | `session_handoff` | `session_id`, `target_harness`, `max_tokens?`, `include_plans?`, `include_diffs?` | Compact, target-safe structured handoff bundle (`summary`, active branch, `PlanEntry`, touched files, predicted `DegradationNotice[]`) | None (RO) |

**Strict Mutation Boundary:** Write operations (`convert`, `sync`, `rollback`, `annotation` writes) are **excluded** from the default MCP tool catalog. Any future opt-in write profile MUST require an explicit administrative enablement flag, per-target path confinement, and mandatory pre-mutation backup enforcement.

---

## 7. Safety, Concurrency, Privacy & Multi-Identity Isolation

### 7.1 Concurrency Control & Atomic Persistence

1. **Non-Blocking Discovery, Locked Mutation (`IncompleteTail` Tolerance):** Read-only operations (`parse_session`, `parse_stream_frame`, `validate_session`, `query_transcript`, `diff_sessions`, `discover_sessions`, `inspect`, MCP tools) open logs/databases in read-only snapshot mode and classify unterminated or partial trailing lines emitted concurrently by a live writer as a soft `IncompleteTail` watermark (`read_offset` advances strictly through the last newline-terminated valid record without failing parsing or emitting false corruption errors). Mutating operations (`convert_session`, `sync_once`, `sync_hook_event`, `watch_sessions`, `rollback_backup`) acquire an exclusive advisory lock keyed by `(canonical_session_id, target_native_path)`.
2. **Active-Writer Avoidance:** Before mutating a harness store, the sync engine checks process/mtime liveness and active bridge/agent locks; if a harness holds an active exclusive write transaction (e.g. a live embedded relational transaction or unclosed JSONL flush), sync transitions to `Deferred` rather than racing.
3. **Atomic Write Guarantee:** Every file write streams to a sibling temporary file in the destination directory, flushes to durable media, and commits via atomic rename. Relational target stores execute inside a single ACID transaction bounded by strict rollback on error.

### 7.2 Backup & Deterministic Rollback Journal

- Before modifying any native session file, relational database, or sidecar directory, the storage layer captures an immutable backup bundle under `<state_root>/backups/<backup_id>/` containing raw file copies/DB snapshots, SHA-256 checksums, target metadata paths, and the canonical entry watermark prior to mutation.
- A transactional **Rollback Journal** tracks every step (`pending` $\to$ `snapshotted` $\to$ `committed` / `failed` $\to$ `rolled_back`). Multi-target sync failures trigger automatic rollback of earlier targets in the same batch; manual `rollback <backup_id>` deterministically restores checksum-verified bytes back into place (refusing to overwrite silently if files changed externally afterward unless `--force` is specified).
- **Dirty-Journal Crash-Recovery Gate:** Before starting any new mutation batch, the storage layer scans `<state_root>/backups/` for any unfinalized `snapshotted` journal left behind by an abnormally terminated process; if one is detected, overlapping mutations MUST refuse immediately with `IntegrityMismatchError` until recovered via `rollback` or explicit operator reconciliation.
- **Bounded Backup Retention & Pruning:** Configurable retention bounds (`max_backups_per_session`, `max_backup_age`, `max_backup_bytes`) deterministically prune finalized (`committed` / `rolled_back`) automatic sync backups while NEVER auto-pruning unfinalized `snapshotted` journals or explicitly tagged manual backups.

### 7.3 Privacy & Secret Redaction Pipeline

Agent Session distinguishes **Private Lossless Archives** from **Shareable / Recalled Exports**:
- **Cryptographic Signature Integrity:** Private round-trip state retains untouched `thinking.signature`, `encrypted_content`, and `EntryOrigin.raw` so same-harness replay never invalidates provider-signed reasoning verification.
- **Configurable Redaction Engine:** Share exports (`convert --redact`) and default MCP outputs pass through a multi-stage sanitizer that:
  1. Scrubs high-entropy secrets, API keys, bearer/OAuth tokens, cloud credentials, PEM private blocks, and **`ExaDev/agent-comms` account invites, connection codes, and passphrase env values** (preserving structural format markers `[REDACTED:<kind>]`).
  2. Strips raw cryptographic opaque blobs and raw payload mirrors by default on MCP reads (`include_reasoning_text` returns only sanitized reasoning prose when safe).
  3. Optionally canonicalizes user home directories and workspace roots (`~`, `$HOME` $\to$ `/workspace/<project>`).

### 7.4 Multi-Identity & Profile Isolation (`ExaDev/agent-shim` Contract)

1. **Config Directory Immutability:** `agent-shim` stores isolated Claude Code profiles under `~/.agent-shim/identities/<id>` and legacy `~/.claude-use` because host keychain logins bind strictly to the exact configuration directory path. `agent-session` MUST discover and index each identity root in place via `CLAUDE_CONFIG_DIR` / identity records and MUST NEVER relocate or merge identity configuration directories.
2. **Symlink Resolution for Shared History:** Where `agent-shim` farm mode shares `projects/` via symlinks across identities, adapters follow directory symlinks explicitly during session enumeration while stamping `session.origin.raw_metadata.identity_id` so attribution never conflates credentials across identities.
3. **Strict Profile Partitioning:** Sync, backup, hookloom memory, and default discovery queries MUST respect active identity/profile boundaries unless a user explicitly requests cross-identity read aggregation. Archived artifacts (`<session-id>.superseded-*` and `<session-id>.orphaned-*`) are tagged as non-live archives so active sync never treats superseded backups as competing live sessions.

---

## 8. Schema Governance & Distribution Architecture

To eliminate custom-domain fragility and version drift across all participating repositories, every repository adheres to a single standardized schema URL and catalog policy:

1. **Canonical Raw Repository URLs (No Custom Domains):** Every published JSON Schema uses `https://raw.githubusercontent.com/<owner>/<repo>/<default-branch>/<schema-path>.json` as its single canonical URL across schema `$id`, emitted `$schema` fields, documentation examples, repository configs, and conformance tests. For `ExaDev/agent-session`, the three canonical URLs are:
   - `https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session.schema.json`
   - `https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-stream.schema.json`
   - `https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-extension.schema.json`
   Local relative paths inside repositories remain intact alongside existing release-asset uploads and CI supply-chain SHA-pinning guards. Release tags remain documented for consumers needing immutable snapshot pinning.
2. **Embeddable Sub-Schema Policy (`trilean` vs. Standalone Documents):** Purely embeddable grammar libraries lacking a top-level document `"$schema"` key (`ExaDev/trilean`'s `trilean.schema.json`) publish under their canonical raw URL (and release-tag pins) so dependent schemas (`crossmap`, `agent-permissions`) can reference stable `$defs`, without registering spurious generic filename globs in public catalogs.
3. **Catalog Registration (`SchemaStore/schemastore`):**
   - Existing stale entries (notably `Agent Permission Policy`, currently pointing at `Mearman/agent-permissions`) are updated to their canonical `ExaDev` raw URL (`https://raw.githubusercontent.com/ExaDev/agent-permissions/main/agent-permissions.schema.json`).
   - New standalone formats register alphabetically in `src/api/json/catalog.json` strictly with unambiguous, non-generic `fileMatch` patterns: `*.agent-session.json`, `*.agent-session-ext.json`, `*.crosswalk.json` / `*.crossmap.json`, `**/hookloom/registry.json`, and `**/.agent-shim.json` / `**/.agent-shim.local.json` / `**/.claude-use.json` / `**/.claude-use.local.json`.
   - Line-delimited streaming files (`*.agent-session.jsonl`) are documented cleanly in the upstream specification and excluded from single-JSON-object catalog globs unless supported explicitly by editor tooling.
   - Upstream schema URL standardization PRs MUST land on each repository's default branch **before** the corresponding `SchemaStore` catalog PR so live schema URL retrieval and coverage checks pass cleanly.
4. **Chained Cross-Origin, Cross-File `$ref` & Multi-Draft Compatibility Strategy:** Where an IDE catalog validator struggles with cross-origin `$ref` links (such as `crossmap` referencing `trilean`'s `#/$defs/PredicateNode`), cross-file `$ref` composition (`agent-session-extension.schema.json` referencing `agent-session.schema.json#/$defs/HarnessExtensionManifest`), or Draft 2020-12 `$dynamicAnchor` hooks, each repository verifies compatibility against SchemaStore's validator suite first and, if required by catalog tooling, publishes a self-contained dereferenced catalog snapshot derived deterministically from the single-source schema definition. Existing single-file draft contracts (such as `ExaDev/agent-permissions`'s Draft-07 schema compatibility) remain preserved during catalog migration.

---

## 9. Architectural Decision Records (ADRs)

| ID | Decision | Rationale & Trade-Offs | Rejected Alternatives |
| :--- | :--- | :--- | :--- |
| **ADR-01** | **Single-mode bidirectional delta sync (`SyncCursor` + `EntryOrigin`)** | Eliminates "two-mode drift" between one-shot conversion and live multi-harness syncing while preserving native histories untouched via echo suppression and compaction epochs. *Trade-off:* requires explicit cursor bookkeeping and Strix rewrite detection. | Separate `import`/`export` engines (causes duplicated lowering rules and rewrite loops); mutating native logs in place (breaks active harness assumptions). |
| **ADR-02** | **Strict Sans-I/O Portable Core separate from Host I/O Adapters** | Allows identical canonical validation, codec parsing, normalization, delta planning, and redaction semantics to run both in standalone CLI/TUI/MCP binaries and in-process inside external hosts (`hookloom`, `agent-permissions`, `agent-shim`). *Trade-off:* requires pure byte/row adapter interfaces. | Monolithic binary coupled to OS filesystem and embedded relational DB I/O (forces brittle subprocess spawning inside 1.5s/3s hooks); duplicating transcript parsers across host repos. |
| **ADR-03** | **Hybrid native storage adapters + `crossmap`/`trilean` declarative core** | Complex transactional DBs, binary wire bytes, compressed archive streams, and streaming dedupe exceed pure declarative mapping, while `crossmap` + `trilean` cleanly power reversible record projections and user JSON extensions. *Trade-off:* maintains two well-defined layers rather than forcing everything into one paradigm. | 100% hand-coded adapters only (blocks JSON-only user extensibility); 100% declarative mappings only (cannot express embedded relational DB transactions, symlinks, or binary wire buffers). |
| **ADR-04** | **Draft 2020-12 `$dynamicAnchor` composition + two-pass `HarnessExtensionManifest`** | Delivers single-pass strict validation in standard Draft 2020-12 tools via `$dynamicRef` while still supporting zero-config self-describing documents and runtime manifest loading. Enforces full `$id#/$defs/...` URIs for cross-validator portability. *Trade-off:* Draft 2020-12 IDE coverage lags Draft-07 slightly. | Open `additionalProperties: true` everywhere (loses typo/contract protection); Draft-07-only core (loses `$dynamicRef` + `unevaluatedProperties` single-pass composition). |
| **ADR-05** | **Read-only-by-default MCP server** | Autonomous agents need safe discovery, search, and handoff recall across harnesses, while mutating active foreign session stores from an agent tool risks feedback loops and corrupted DBs. Write operations stay on CLI/TUI with dry-run & backups. | Full read/write MCP server by default (high blast radius on live agent stores). |
| **ADR-06** | **Mandatory pre-mutation backup/rollback journal + archive/redaction separation** | Preserves cryptographic reasoning signatures intact in private archives for lossless replay while ensuring redacted shares and MCP recalls never leak tokens or `agent-comms` invites. | In-place mutation without snapshots (irreversible corruption risk on crash); stripping signatures at ingest time (breaks provider cryptographic continuity). |
| **ADR-07** | **Canonical `raw.githubusercontent.com/<owner>/<repo>/<default-branch>/...` schema URLs** | Zero custom-domain/DNS/content-mirror lock-in, immediate CI/git alignment across 6 schema-producing repos, clean SchemaStore catalog verification, and preserved tag pinning for release artifacts. | Bespoke custom domain hosting (operational and DNS maintenance burden prior to ecosystem stability); content-delivery package-versioned URLs (couples SchemaStore catalog updates to minor package releases). |
| **ADR-08** | **Strict in-place `agent-shim` identity isolation** | Respects host keychain path bindings (`~/.agent-shim/identities/<id>`, `~/.claude-use`), follows shared `projects` symlinks safely, and prevents cross-identity credential or history bleeding. | Merging or relocating identity directories into one global folder (breaks host authentication immediately). |
| **ADR-09** | **Library-first layered facade with zero global state (CLI/TUI/MCP as thin shells)** | Separates the embeddable zero-I/O Portable Sans-I/O Library and injectable-port Native Host Library from presentation shells (`CLI`, `TUI`, `MCP`) with zero mutable singletons, enabling deterministic simulation, multi-tenant embedding, safe concurrency, and additive foreign-language bindings. *Trade-off:* requires explicit registry and port injection on builders rather than ambient globals. | CLI-first monolith with global extension registries (forces brittle subprocess spawning for external orchestrators, breaks reentrancy, and couples interactive terminal dependencies into non-interactive callers). |
| **ADR-10** | **Single-source core with generated isomorphic and native host bindings** | Generates all foreign-language and portable-runtime SDKs directly from the single canonical library facade (`Section 6.1`) during packaging—automatically adapting between sandboxed portable execution and direct host-runtime execution without duplicating business logic or committing hand-authored wrapper runtimes—while sibling interactive tools expose thin in-process host-plugin entrypoints (keeping any browser console UI cleanly isolated as static presentation assets). *Trade-off:* imposes strict host-lifecycle rules (zero process-global signal handlers, aborts, or unmanaged unwinds across language boundaries) and generated binding build steps. | Maintaining parallel hand-written multi-language reimplementations (guaranteed semantic drift) or wrapping subprocess CLI invocations behind foreign-language shims (adds startup latency, process-management fragility, and blocks synchronous in-process host plugins). |

---

## 10. Refinement & Convergence Appendix

This architecture underwent fourteen structured critique-and-refinement cycles until automated checks and adversarial review produced zero remaining findings:

| Pass | Scope & Focus | Key Defects Uncovered & Resolved | Verification Outcome |
| :--- | :--- | :--- | :--- |
| **Pass 1** | Initial architecture synthesis | Drafted system context, 7-harness table, lossless closure invariants, single-mode delta state machine, Sans-I/O firewall, `$dynamicAnchor` extensibility, CLI/TUI/MCP surfaces, safety/privacy/isolation boundaries, schema governance, and ADRs. | Diagnostic scan surfaced implementation/format leaks, historical draft labels, and missing edge quirks. |
| **Pass 2** | Edge cases, agnosticism & governance URLs | Enriched Codex (`thread_history_1.sqlite`, `session_index.jsonl`, `.jsonl.zst`), Claude (`tasks/`, `teams/`, `jobs/`, `history.jsonl`, `local_*.json`), AGY (`GENERIC`-to-`tool_calls` correlation), and T3 Code (`_provider_threads` dedup); added `ProviderBinding` deduplication, `IncompleteTail` EOF tolerance, and offline-only extension resolution; purged concrete database engine, archive codec, binary wire version, parser flag, content-delivery mirror, and historical draft domain references; listed explicit raw `ExaDev/agent-session` URLs in Section 8. | Check 1 (0 leaks), Check 2, and Check 3 passed; Check 4 flagged omitted URL sync across companion doc. |
| **Pass 3** | Schema-precision & policy alignment | Cross-checked every identifier directly against `agent-session.schema.json` and `agent-session-stream.schema.json`: removed phantom container/digest/URI names in favor of exact v1.0.0 7-frame stream rotation and `extensions[*].schema`/`manifest`/`schemas.composed_session_schema_uri`/`declarative_mappings[*].spec_uri`; replaced vague placeholders and verbs (`etc.`, `handle`) with exact 8 `ExtensionCapabilities` fields and `execute`; fixed `Tunneling` typo, Section 4/5.4 embedded database & compressed stream labels, Goal 4 wording (`Declarative-First`), and `ext` CLI offline consistency; qualified `AgyHarnessState.raw_summary_protobuf_b64` and `session.origin.raw_metadata.identity_id`. | Automated Check 1 (strict agnosticism rules), Check 3, and Check 4 all passed cleanly. |
| **Pass 4** | Verb precision tightening | Replaced remaining imprecise verb (`→ cannot express`) in ADR-03; cross-verified bidirectional parity across every section against `SPEC.md` and `docs/IMPLEMENTATION_PLAN.md`. | Zero mismatches against primary schemas or sibling contracts. |
| **Pass 5** | Adversarial zero-findings gate (v1 baseline) | Re-ran complete adversarial review, strict implementation-agnosticism lint, schema token verification, relative link resolution, Mermaid validation, and zero-runtime-code verification. | Converged v1 baseline: 0 findings remaining. |
| **Pass 6** | Programmatic library architecture & deep audit | Added first-class programmatic library contracts (`Portable Sans-I/O Library` and `Native Host Library`), Goal 5/Section 2/Section 4 caller topologies, Section 6.1 capability matrix & invariants (9 discriminated error kinds, resource/decompression bounds, bounded streaming `IncompleteTail`, zero global state + thread safety + cancellation, backward-compatible evolution), CLI/TUI/MCP delegation to Section 6.1, Section 7.1 library lock rules, `ADR-09`, clarified `diff_sessions` structural delta and instance-scoped extension registration. | Strict Check 1 agnosticism lint (`0` violations across expanded rules) & Checks 3–4 passed. |
| **Pass 7** | CLI/TUI/MCP-to-library 1-to-1 traceability | Audited every CLI verb (`6.2`), TUI workflow (`6.3`), and MCP surface (`6.4`) against Section 6.1; uncovered missing health-audit and dry-run library entrypoints and added `diagnose_environment` (`HealthReport` powering CLI `doctor`) plus explicit `dry_run` flags on `ConvertOptions` and `SyncOptions`. | Verified complete bidirectional traceability across all surfaces. |
| **Pass 8** | Adversarial zero-findings gate (library release) | Verified 1-to-1 symbol parity across both documents (all 9 error kinds, 7 `SyncEvent` variants, 4 resource caps, 4 injectable host ports, and `diagnose_environment`), heading continuity (`6.1`–`6.4`), Check 1 agnosticism lint, Mermaid validity, relative links, and zero runtime code files. | Converged library baseline: 0 findings remaining. |
| **Pass 9** | Ecosystem boundary, host-lifecycle safety & `ADR-10` | Updated Section 2, Section 4, Section 6.1 (Invariant 4), and `ADR-10` for multi-repository native library consolidation, generated isomorphic portable/host SDKs, direct in-process host-plugin entrypoints, isolated browser console presentation assets, and strict host-lifecycle signal/abort/unwind containment. | Expanded Check 1 agnosticism lint & Check 4 parity checks passed. |
| **Pass 10** | Watch-loop clarity & cross-document tightening | Clarified `Profile B` filesystem watch-loop cancellation in Section 4 so host-embedded libraries never imply process-global OS signal handlers conflicting with Section 6.1 Invariant 4; verified Section 2 and Section 8 parity against primary schemas. | Automated vague-word, KaTeX parity & Check 1–4 scans passed cleanly. |
| **Pass 11** | Adversarial zero-findings gate (pure-ecosystem & isomorphic release) | Re-ran expanded implementation-agnosticism lint, relative link resolution, KaTeX dollar parity, Mermaid validation, zero vague-verb checks, zero-runtime-code audit, and 1-to-1 parity with `docs/IMPLEMENTATION_PLAN.md`. | Converged pure-ecosystem baseline: 0 findings remaining. |
| **Pass 12** | System context diagram, sync state machine & Projection Ledger | Updated Section 2 Mermaid diagram to reflect direct Native Host Library (`Profile B`) linkages matching the Boundary Matrix; fixed Section 3.4 transition defects (moved rollback from `PreMutationBackup` to `CommittingPeers`, added backup-failure return to `Idle`, added no-op `AdvancingCursors` bypass, added dirty-journal guard and lock-release transitions), and specified the **Bidirectional Projection Ledger** for deterministic echo suppression when targets mint fresh native identifiers. | Diagram-to-matrix parity, state-machine completeness & Check 1–3 passed. |
| **Pass 13** | Error exit mapping, dirty-journal recovery, retention & `$ref` compat | Mapped all 9 discriminated error kinds (including `CodecError`, `ResourceLimitExceeded`, `IntegrityMismatchError`, and retry-budget-exhausted `LockContentionDeferred`) unambiguously to CLI exit codes `1`–`4` across Sections 6.1–6.2; added Section 7.2 **Dirty-Journal Crash-Recovery Gate** and bounded retention limits (`max_backups_per_session`, `max_backup_age`, `max_backup_bytes`); expanded Section 8.4 for cross-file extension schema references and Draft-07 compatibility preservation. | Expanded Check 1 & 1-to-1 contract parity checks passed cleanly. |
| **Pass 14** | Adversarial zero-findings gate (primary-source & state-machine release) | Re-ran expanded implementation-agnosticism lint, Mermaid validation, KaTeX dollar parity, vague-word lint, relative link resolution, 1-to-1 operation parity against `docs/IMPLEMENTATION_PLAN.md`, and zero-runtime-code verification. | **Converged: 0 findings remaining.** |
