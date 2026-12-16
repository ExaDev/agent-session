# Agent Session Format v1.0.0 Specification

- **Canonical Document Schema:** [`schema/agent-session.schema.json`](schema/agent-session.schema.json) (`$id: https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session.schema.json`)
- **Append-Only Stream Frame Schema:** [`schema/agent-session-stream.schema.json`](schema/agent-session-stream.schema.json) (`$id: https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-stream.schema.json`)
- **Extension Manifest Schema:** [`schema/agent-session-extension.schema.json`](schema/agent-session-extension.schema.json) (`$id: https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session-extension.schema.json`)
- **JSON Schema Standard:** Draft 2020-12
- **Supported Harnesses:** `codex`, `claude-code`, `agy`, `pi`, `t3code`, `strix`, `kilo` (+ `custom` and namespaced extensions `x-<slug>` / `<reverse.dns>:<slug>`)

---

## 1. Purpose & Design Goals

**Agent Session** is a canonical Intermediate Representation (IR) defined in strict JSON Schema Draft 2020-12 (`additionalProperties: false` and `unevaluatedProperties: false` across all canonical objects). It solves two distinct problems without forcing a two-mode split:

1. **Bidirectional Lossless Round-Tripping ($H \leftrightarrow \text{Agent Session} \leftrightarrow H$ and $A \to \text{Hub} \to A$):**
   Every session construct, tree/DAG pointer, cryptographic thinking signature, protobuf binary step, SQLite index projection, and sidecar artifact from any of the seven harnesses is modeled natively without dropping unmapped bytes.
2. **Single-Mode Bidirectional Delta Synchronization ($A \leftrightarrow B \leftrightarrow C$):**
   By attaching per-entry provenance (`EntryOrigin`), per-harness watermarks (`SyncCursor`), and explicit cross-provider lowering rules (`FidelityReport`), a session can remain continuously synchronized across multiple harnesses at idle/turn boundaries without ever rewriting a harness's own native history.

---

## 2. Schema Architecture

### 2.1 Top-Level Document (`agent-session.schema.json`)

| Property | Required | Type / Ref | Purpose |
| :--- | :---: | :--- | :--- |
| `$schema` | No | `string` (`uri-reference`) | Core schema URI or user-composed extension schema URI |
| `spec_version` | Yes | `"1.0.0"` | Specification version constant |
| `extensions` | No | `ExtensionDeclarationMap` | In-document extension declarations keyed by namespaced harness ID (`version`, `schema`, `manifest`, `required`) |
| `session` | Yes | `SessionMetadata` | Logical ID, title, slug, timestamps, workspace/git, origin, active state, usage totals, `provider_bindings`, `sync_cursors` |
| `streams` | Yes | `ExecutionStream[]` (`minItems: 1`) | Root (`main`), subagents, workflow agents, fork branches, or orchestration nodes |
| `entries` | Yes | `SessionEntry[]` | Ordered canonical timeline entries across all streams |
| `artifacts` | No | `ExternalArtifact[]` | Sidecar files (AGY `brain/*.md`, Strix `vulnerabilities.json`, Claude `file-history`, etc.) |
| `harness_state` | No | `HarnessStateMap` | Strictly typed per-harness auxiliary tables, raw dual-write archives, snapshots, and `$dynamicRef`-extensible user harness state |
| `fidelity_report` | No | `FidelityReport` | Audit summary (`lossless`, `mode`, typed `degradations[]`) |

### 2.2 Stream Graph & Topology (`ExecutionStream` + `EntryBase`)

Agent Session represents linear sequences, multi-root trees (Pi), Git-like DAGs (Claude Code), and hierarchical orchestration graphs (T3 Code, Strix, Codex) in a single graph model:

- **Streams (`streams[]`):** Every entry belongs to a `stream_id`. Child streams record `parent_stream_id`, `spawned_by_entry_id`, `spawned_by_tool_call_id`, `depth`, `role`, `nickname`, `agent_path`, `status`, `wait_kind`, and `fork_lineage`.
- **Within-stream topology (`EntryBase`):**
  - `seq`: 0-based monotonic sequence index.
  - `parent_id`: Nullable parent entry pointer (forms trees/DAGs in Pi & Claude Code; linear chains or `null` in linear stores).
  - `logical_parent_id`: Bridges compaction boundaries where `parent_id` resets to `null` (Claude Code `compact_boundary.logicalParentUuid`).

### 2.3 Canonical Entry Union (`SessionEntry`, 16 Variants)

All 16 variants inherit `EntryBase` via `allOf` + `unevaluatedProperties: false` and discriminate on `kind`:

| `kind` | Semantics | Primary Native Sources |
| :--- | :--- | :--- |
| `system_context` | Full prompt/tools baseline, incremental section/tool diffs, or epoch baseline | Pi `message:system` diffs, Claude `prompt_snapshot`/`deferred_tools_record`, Codex `session_meta.base_instructions`/`dynamic_tools`, Kilo `session_context_epoch` |
| `user_message` | Human prompt, meta injection, queued/steered prompt, notification, or compact summary | Codex `event_msg`/`response_item`, Claude `user`/`queued_command`, AGY `USER_INPUT`, Pi `user`, Kilo `user`/`session_input`, Strix `user`, T3 `messages` |
| `assistant_message` | Model response with ordered `ContentBlock[]`, `message_id`, `model`, `stop_reason`, `usage` | All 7 harnesses (deduplicated per `message.id` on Claude Code) |
| `tool_execution` | Standalone tool execution step with `call_id`, `status`, `arguments`, `structured_output` | AGY `GENERIC`, T3 `turn_items`, Codex `function_call_output`, Strix `function_call_output` |
| `compaction` | Context-window reset (`auto`, `manual`, or `destructive_rewrite`) | Codex `compacted`, Claude `compact_boundary`, Pi `compaction`, Kilo `compaction`, Strix `<conversation-checkpoint>` |
| `branch_summary` | Summary of abandoned tree branch | Pi `branch_summary` |
| `context_edit` | Non-destructive branch-relative omission/replacement of an earlier entry | Pi `context_edit` |
| `model_change` | Mid-session model, thinking effort, or agent switch | Pi `model_change`/`thinking_level_change`, Kilo `model-switched`/`agent-switched`, Codex `turn_context`, AGY `USER_SETTINGS_CHANGE` |
| `usage_event` | Out-of-band token/cost accounting excluded from LLM context | Pi `usage`, Codex `token_usage_record`/`token_count`, Kilo `step-finish` |
| `permission_event` | Tool/file approval or denial with scope (`once`, `workspace`, `project`, etc.) | AGY `TrajectoryPermissions`, Strix `approval-history`, Kilo `permission`, T3 `runtime_requests` |
| `checkpoint` | Workspace snapshot, file backup, unified diff blob, or revert/rewind marker | Claude `file-history-snapshot`, Kilo `snapshot`/`revert`, T3 `checkpoints`/`checkpoint_diff_blobs`, AGY `CHECKPOINT` |
| `plan` | Implementation plan or todo checklist (`markdown`, `todos`, `structured`) | AGY `implementation_plan.md`/`task.md`, Kilo `todo`, T3 `plans`, Claude `plans`/`todos` |
| `inter_agent_message` | Agent-to-agent mailbox/communication message | Codex `inter_agent_communication`, AGY `brain/messages/<uuid>.json`, Strix `mailboxes` |
| `annotation` | Label, bookmark, custom title, or leaf summary | Pi `label`/`session_info`, Claude `summary`/`custom-title`, Codex `session_index.jsonl`, AGY `annotations/*.pbtxt` |
| `system_event` | Turn duration, API error, local slash command, shell execution, context handoff | Claude `system/*`, AGY `SYSTEM_MESSAGE`/`ERROR_MESSAGE`, Codex `TurnContext`/`WorldState`, Kilo `Shell`, T3 `orchestration_v2_events` |
| `custom` | Extension persistence or tunneled `agent-session.envelope.v1` payload | Pi `custom`/`custom_message`, Agent Session `TunnelEnvelope` |

### 2.4 Content Block Union (`ContentBlock`, 7 Variants)

Discriminated on `type`:
1. `text` (`text`, optional `synthetic`, `ignored`)
2. `reasoning` (`text`, `redacted`, `signature`, `encrypted_content`, `provider_metadata`, `raw_thinking`)
3. `tool_call` (`call_id`, `name`, `canonical_tool`, `arguments`, `arguments_raw`, `server_name`, `provider_executed`, `provider_metadata`)
4. `tool_result` (`call_id`, `tool_name`, `is_error`, `status`, `content`, `structured_output`, `duration_ms`)
5. `media` (`media_type`, `mime_type`, `encoding` in `base64|uri|file_id|elided`, `data`, `uri`, `file_id`, `elided_placeholder`, `transcript`)
6. `file_ref` (`path`, `uri`, `mime_type`, `range`, `content`)
7. `provider_opaque` (`provider`, `native_type`, `payload`)

### 2.5 Append-Only Stream Schema (`agent-session-stream.schema.json`)

For incremental JSONL storage or IPC streaming, `agent-session-stream.schema.json` defines 7 frame records referencing `agent-session.schema.json#/$defs`:
- `header` (`spec_version`, `extensions`, `session`, `timestamp`)
- `stream` (`ExecutionStream`)
- `entry` (`SessionEntry`)
- `artifact` (`ExternalArtifact`)
- `harness_state` (`harness` + `allOf` `if`/`then` dispatch to the matching built-in `*HarnessState` plus `$dynamicRef` `#extStreamHarnessState` for custom harnesses)
- `cursor` (`harness`, `SyncCursor`, `updated_at`)
- `tunnel_envelope` (`TunnelEnvelope`)

---

## 3. Lossless Round-Trip Guarantees

### 3.1 Same-Harness Lossless Round-Trip ($H \to \text{Agent Session} \to H$)

Three schema constructs ensure zero data loss when converting back to the originating harness:
1. **`EntryOrigin.raw` & `EntryOrigin.raw_protobuf_b64`:** Preserves verbatim JSON records (e.g. Codex dual-channel `response_item` + `event_msg` + `CodexHarnessMetadata`) and raw Protobuf 3 wire bytes (necessary for AGY where Proto3 omits default `0`/`false`/`""` fields on the wire).
2. **`HarnessStateMap` (`harness_state.<harness>`):** Stores auxiliary non-timeline structures verbatim:
   - `codex`: `state_5.sqlite` row, `thread_history_projection_state`, `session_index_entries`, `.jsonl.zst` flag.
   - `claude-code`: `raw_line_archive` (exact pre-dedupe multi-fragment `assistant` lines and pre-compaction duplicate UUIDs), `sessions_index_entry`, Desktop `local_*.json`, `workflow_manifests`.
   - `agy`: `trajectory_meta`, `summary_row`, `raw_summary_protobuf_b64`, `gen_metadata_blobs`, `executor_metadata_blobs`, `annotation_title_pbtxt`.
   - `pi`: `header_version` (`1|2|3`), `parent_session`, `root_entry_ids`.
   - `t3code`: `runs`, `run_attempts`, `nodes`, `command_receipts`, `effect_outbox`, `context_handoffs`, `raw_events`.
   - `strix`: `AgentCoordinator.snapshot()` (`coordinator_snapshot`), `targets_info`, `approval_history_path_hash`, `destructive_compaction_count`.
   - `kilo`: V1 `v1_raw_messages` / `v1_raw_parts`, `v2_context_epoch`, `pending_inputs` (`steer`/`queue`), `event_sequence`, `raw_events`.
3. **`ExternalArtifact` (`artifacts[]`):** Preserves sidecar files (`brain/*.md`, `vulnerabilities.json`, backup blobs).

### 3.2 Cross-Harness Lossless Hub Tunneling ($A \to \text{Hub} \to A$)

Hubs with non-LLM-visible extension storage (`pi` `custom` entries with `participates_in_context: false`, `kilo` `session.metadata`/`event`, `t3code` `orchestration_v2_events`) can embed a `TunnelEnvelope` (`custom_type: "agent-session.envelope.v1"` enforced via `if`/`then` in `CustomEntry`). When re-exporting from the hub back to `A`, `TunnelEnvelope.document` or `TunnelEnvelope.entry_origins` restores `A`'s exact native structures with `fidelity_report.lossless = true` (`mode: "tunneled"`).

### 3.3 Single-Mode Bidirectional Delta Synchronization

Rather than rewriting a harness's own history, a sync engine maintains one canonical Agent Session log plus `session.sync_cursors[harness]`:
- **Append-only harnesses (`codex`, `claude-code`, `pi`, `agy` mirror):** Tail via `native_byte_offset` + `native_seq`; append only foreign entries (`entry.origin.harness != target`).
- **Strix destructive compaction detection:** Compare `(native_row_count, native_first_row_id, native_first_row_hash)` against `SyncCursor`. When `clear_session()` shrinks or replaces `agents.db` with a `<conversation-checkpoint>`, increment `compaction_epoch` and append a `compaction` entry (`trigger: "destructive_rewrite"`) to the canonical timeline without erasing earlier entries.

---

## 4. Exact 7-Harness Mapping Matrix

| Concept | Codex | Claude Code | AGY | Pi | T3 Code | Strix | Kilo |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Canonical File / DB** | `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl[.zst]` | `~/.claude/projects/<slug>/<uuid>.jsonl` | `~/.gemini/antigravity[-cli]/conversations/<uuid>.db` | `~/.pi/agent/sessions/--<cwd>--/<ts>_<id>.jsonl` | `~/.t3/userdata/statev2.sqlite` | `./strix_runs/<run>/.state/agents.db` | `~/.local/share/kilo/kilo.db` |
| **Index / Metadata DB** | `state_5.sqlite`, `thread_history_1.sqlite`, `session_index.jsonl` | `sessions-index.json`, `history.jsonl`, Desktop `local_*.json` | `conversation_summaries.db` (+ FTS5), `annotations/<uuid>.pbtxt` | None (self-contained) | `orchestration_v2_projection_*`, `server-owner.sqlite` | `run.json`, `.state/agents.json` | `session`, `project`, `project_directory` |
| **Entry Sequence / Graph** | `ordinal` (linear per rollout) | `uuid` / `parentUuid` / `logicalParentUuid` (DAG) | `steps.idx` / `step_index` (linear) | `id` / `parentId` (multi-root tree) | `sequence` + `_nodes.parent_node_id` | `agent_messages.id` + `agents.json.parent_of` | `message.time_created` (V1) / `session_message.seq` (V2) |
| **System & Tools Baseline** | `session_meta.base_instructions`, `dynamic_tools` | `attachment:prompt_snapshot`, `deferred_tools_record` | `gen_metadata` `system_prompt` | `message:system` `sections` + `toolsAdded`/`toolsRemoved` | `context_handoffs` / provider config | Initial seeded input item | `session_context_epoch` |
| **Compaction** | `compacted.replacement_history` | `system:compact_boundary` + `isCompactSummary` | `CHECKPOINT` / trajectory checkpoint | `compaction` (`firstKeptEntryId`, `systemMessage`) | Provider-managed + `context_handoffs` | In-place `clear_session()` + `<conversation-checkpoint>` | `compaction` part (V1) / `session_message` (V2) |
| **Permissions / Approvals** | `turn_context` `approval_policy` | `permission-mode` / hooks | `steps.permissions` (`TrajectoryPermissions`) | Extension hooks | `runtime_requests` | `~/.strix/approval-history/<hash>.jsonl` | `permission` table + `session.permission` |
| **Checkpoints / File State** | `FileChange` items | `file-history-snapshot` + `file-history/` | `brain/*.md`, `steps/<idx>/output.txt` | Workspace-external | `checkpoint_scopes`, `checkpoints`, `checkpoint_diff_blobs` | `vulnerabilities.json`, `penetration_test_report.md` | `snapshot/` (Git), `session_diff/`, `session.revert` |
| **Subagent Streams** | Separate rollout (`parent_thread_id`, `agent_path`) | `subagents/[workflows/<run>/]agent-<id>.jsonl` + `.meta.json` | Child `<uuid>.db` + `parent_conversation_id` | `parentSession` / extensions | `_subagents` + `_provider_threads` | Shared `agents.db` keyed by `session_id = agent_id` | `session.parent_id` + V1 `subtask` part |

---

## 5. Canonical Tool Table & Cross-Provider Lowering Rules

### 5.1 Canonical Primitive Mapping (`CanonicalToolName`)

| `canonical_tool` | Codex | Claude Code | AGY | Pi | Kilo | Strix | T3 Code |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| `read_file` | `read_file` | `Read` | `view_file` | `read` | `read` | `read_file` | `read_file` |
| `write_file` | `write_file` | `Write` | `write_to_file` | `write` | `write` | `write_file` | `write_file` |
| `edit_file` | `apply_patch` | `Edit` | `replace_file_content` | `edit` | `edit` | `apply_patch` | `edit_file` |
| `delete_file` | `apply_patch` | `Bash` | `code_action` | `bash` | `bash` | `shell` | `delete_file` |
| `shell` | `exec_command` | `Bash` | `run_command` | `bash` | `bash` | `shell` | `shell` |
| `grep` | `grep_files` | `Grep` | `grep_search` | `grep` | `grep` | `grep` | `grep` |
| `glob` | `find_files` | `Glob` | `find_by_name` | `find` | `glob` | `find` | `glob` |
| `list_dir` | `list_dir` | `Bash` | `list_dir` | `ls` | `list` | `shell` | `list_dir` |
| `web_search` | `web_search` | `WebSearch` | `search_web` | `web_search` | `websearch` | `web_search` | `web_search` |
| `web_fetch` | `open_page` | `WebFetch` | `read_url_content` | `web_fetch` | `webfetch` | `web_fetch` | `web_fetch` |
| `spawn_agent` | `spawn_agent` | `Agent` | `invoke_subagent` | `subagent` | `task` | `create_agent` | `spawn_agent` |
| `ask_user` | `request_user_input` | `AskUserQuestion` | `ask_question` | `ask_user` | `question` | `wait_for_user` | `ask_user` |

### 5.2 Semantic Lowering & Fidelity Codes (`DegradationCode`)

When lowering from source $A$ to foreign runtime $B$ (where $A \neq B$), implementations MUST record any lossy transformation in `fidelity_report.degradations[]`:

- **`STRIPPED_CRYPTO_REASONING`:** Foreign Anthropic `thinking.signature` / `redacted_thinking` or OpenAI `encrypted_content` MUST be stripped before passing to another provider's API; plain-text `reasoning.text` is retained where present.
- **`FOLDED_FOREIGN_TOOL`:** Tool invocations lacking a native equivalent in $B$ (e.g. Strix `caido_proxy_replay` or MCP tools absent in $B$) MUST be folded into structured assistant/user text context rather than emitting invalid tool-call schemas.
- **`FLATTENED_INACTIVE_BRANCH`:** Multi-branch trees (Pi) or DAG forks (Claude Code) projected to linear targets (`codex`, `agy`, `strix`, `kilo`) follow the active leaf path (`active_leaf_id` $\to$ root) or split into separate sessions.
- **`DROPPED_CONTEXT_EDIT`:** Pi non-destructive `context_edit` overlays are applied when projecting active context to linear targets without a native `context_edit` entry type.
- **`TRUNCATED_DESTRUCTIVE_COMPACTION`:** Recorded if reading a Strix `agents.db` directly after an unobserved in-place compaction rewrite.
- **`LOST_TOOL_CALL_ID_LINK`:** Recorded when reading standalone AGY JSONL transcripts without `conversations/<uuid>.db` (where `GENERIC` steps correlate to `PLANNER_RESPONSE.tool_calls` only by sequence).
- **`APPROXIMATED_COMPACTION_BOUNDARY` / `DOWNGRADED_PERMISSION_GRANT` / `OMITTED_SIDECAR_ARTIFACT` / `UNMAPPED_CUSTOM_ENTRY` / `PROTOBUF_BEST_EFFORT_DECODE`:** Recorded for target-unsupported structural boundaries, permission scopes, sidecar artifacts, extension entries, or undecoded protobuf fields.

---

## 6. User Extensibility Architecture

Agent Session supports user-defined harnesses and structured extension payloads purely in JSON Schema Draft 2020-12 without forking `schema/agent-session.schema.json`, combining static `$dynamicAnchor`/`$dynamicRef` composition with declarative `extensions` and `HarnessExtensionManifest` descriptors.

### 6.1 Reserved Extension Namespaces

To guarantee zero collisions with future built-in Agent Session identifiers while preserving strict validation:

| Identifier Type | Allowed Extension Pattern | Examples |
| :--- | :--- | :--- |
| `ExtensionHarnessName` / `HarnessName` | `^x-[a-z0-9]+(?:-[a-z0-9]+)*$` or reverse-DNS `^[a-z][a-z0-9-]*(?:\.[a-z0-9-]+)+:[a-z0-9]+(?:-[a-z0-9]+)*$` | `x-cursor`, `com.cursor:ide` |
| `CanonicalToolName` (extension) | `<extension_harness>:<tool_slug>` (`_[a-z0-9]+` segments) | `x-cursor:composer_apply` |
| `DegradationCode` (extension) | `^X_[A-Z0-9]+(?:_[A-Z0-9]+)*$` | `X_CURSOR_COMPOSER_TAB_DROPPED` |

### 6.2 Static Single-Pass Composition (`$dynamicAnchor` / `$dynamicRef`)

`agent-session.schema.json` and `agent-session-stream.schema.json` expose seven `$dynamicAnchor` extension hooks:

| Anchor | Target Definition | Default Behavior in Core | Extension Override Pattern |
| :--- | :--- | :--- | :--- |
| `#extHarnessName` | `HarnessName` | Matches `ExtensionHarnessName` | Enumerate exact extension slug(s) |
| `#extCanonicalToolName` | `CanonicalToolName` | Matches `<ext>:<tool_slug>` | Enumerate exact custom tool IDs |
| `#extDegradationCode` | `DegradationCode` | Matches `X_*` | Enumerate custom `X_*` codes |
| `#extHarnessStateMap` | `HarnessStateMap` (`unevaluatedProperties: false`) | Allows `x-*` / `<dns>:<slug>` objects | Strictly type `properties["<ext>"]` |
| `#extCustomEntry` | `CustomEntry` (`unevaluatedProperties: false`) | No extra constraints | `if`/`then` on `custom_type` -> `data` |
| `#extOpaqueBlock` | `ProviderOpaqueBlock` (`unevaluatedProperties: false`) | No extra constraints | `if`/`then` on `provider` + `native_type` -> `payload` |
| `#extStreamHarnessState` | `agent-session-stream.schema.json` `harness_state` frame | No extra constraints | `if`/`then` on `harness` -> `state` |

A user extension schema sets `"$ref": "https://raw.githubusercontent.com/ExaDev/agent-session/main/schema/agent-session.schema.json"` (or `agent-session-stream.schema.json`) and redeclares the `$dynamicAnchor` definitions under its own `$defs`.

- **Multi-extension composition:** Because Draft 2020-12 resolves `$dynamicRef` to the outermost dynamic scope, combining multiple harnesses (e.g. `x-cursor` + `x-aider`) uses a small wrapper schema whose `#extHarnessStateMap`, `#extCustomEntry`, etc. merge both extensions via `allOf` / combined enums.
- **Cross-validator `$id` URI rule:** Inside any `$dynamicAnchor` subschema, always write full `$id#/$defs/...` `$ref` URIs (for example `"https://example.com/agent-session/extensions/x-cursor.agent-session.schema.json#/$defs/CursorHarnessState"`) rather than bare relative `"#/$defs/..."` pointers. In Python `referencing` / `jsonschema`, `$dynamicAnchor` resolution via `resolver.in_subresource(...)` otherwise inherits the caller resource's base URI and fails on relative `#/$defs/...` lookups.

### 6.3 In-Document `extensions` & `HarnessExtensionManifest`

- **In-document `extensions` map:** Session roots and JSONL `header` frames accept an optional `extensions` object keyed by `ExtensionHarnessName` (`version`, `schema`, `manifest`, `required`, `description`, `config`). When `required: true`, unaware consumers MUST reject rather than silently dropping extension semantics; when `required: false`, unaware consumers may preserve or tunnel extension state opaquely.
- **`HarnessExtensionManifest` (`schema/agent-session-extension.schema.json` $\to$ `agent-session.schema.json#/$defs/HarnessExtensionManifest`):** Standalone `*.agent-session-ext.json` descriptors register `harness_id`, `storage` hints, structural `capabilities`, `composed_session_schema_uri` / `composed_stream_schema_uri`, embedded Draft 2020-12 sub-schemas (meta-validated against `https://json-schema.org/draft/2020-12/schema` for `harness_state`, `custom_entries[custom_type]`, and `opaque_blocks[native_type]`), bidirectional `tool_aliases`, custom `degradation_codes`, and `declarative_mappings`.
- **Two-pass dynamic validation:** Documents pointing only at core `agent-session.schema.json` validate core structure in pass 1, then an extension-aware validator extracts each declared manifest's `schemas.*` definitions (or composed schema URI) to validate `harness_state[id]`, `CustomEntry.data`, and `ProviderOpaqueBlock.payload` in pass 2.

### 6.4 Declarative JSON Boundary vs. Adapter Code

JSON manifests and schemas fully cover harness registration, capability negotiation, strictly typed state/tunnel payloads, tool alias tables, custom degradation codes, and references to declarative JSON mapping specs (such as `crossmap` crosswalks under `declarative_mappings`). Native storage I/O (SQLite database extraction, Protobuf wire decoding, multi-file sidecar layout, byte-offset tailing) and stateful lowering still require runtime adapter code.

---

## 7. Validation

Using any JSON Schema Draft 2020-12 validator (e.g. Python `jsonschema.Draft202012Validator` with `FormatChecker` and a `referencing.Registry` loading `schema/agent-session.schema.json`, `schema/agent-session-stream.schema.json`, `schema/agent-session-extension.schema.json`, and extension schemas under `examples/extensions/`):

1. Core schemas (`agent-session.schema.json`, `agent-session-stream.schema.json`, `agent-session-extension.schema.json`) and composed extension schemas (`examples/extensions/x-cursor.agent-session.schema.json`, `examples/extensions/x-cursor.agent-session-stream.schema.json`) validate cleanly against the Draft 2020-12 meta-schema (`check_schema`).
2. All 8 core harness proof files in `examples/*.agent-session.json` and frames in `examples/session-stream.agent-session.jsonl` validate cleanly.
3. `examples/extensions/x-cursor.agent-session-ext.json` validates against `agent-session-extension.schema.json` (and embedded sub-schemas validate extracted instance slices).
4. `examples/extensions/x-cursor.agent-session.json` and `examples/extensions/x-cursor-stream.agent-session.jsonl` validate against both the core schemas and the composed `x-cursor` schemas.
