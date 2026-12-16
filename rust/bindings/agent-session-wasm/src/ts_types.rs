//! TypeScript ambient definitions emitted verbatim into the generated `.d.ts` by `wasm-bindgen`.

use wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen(typescript_custom_section)]
const AGENT_SESSION_TS_DEFS: &str = r#"
export type ErrorKind =
  | "validation_error"
  | "codec_error"
  | "required_extension_refusal"
  | "strict_lossless_refusal"
  | "conflict_error"
  | "lock_contention_deferred"
  | "io_error"
  | "integrity_mismatch_error"
  | "resource_limit_exceeded";

export interface AgentSessionErrorEnvelope {
  code: string;
  kind: ErrorKind;
  message: string;
  path?: string;
  recoverable: boolean;
}

export interface AgentSessionWasmError extends Error {
  code: string;
  kind: ErrorKind;
  path?: string;
  recoverable: boolean;
}

export type BuiltinHarness =
  | "codex"
  | "claude-code"
  | "agy"
  | "pi"
  | "t3code"
  | "strix"
  | "kilo";

export type HarnessName = BuiltinHarness | string;

export type CrosswalkMappingScope =
  | "session"
  | "entry"
  | "harness_state"
  | "tool_call";

export type ConflictPolicy = "ForkBranch" | "StrictLinear" | "fork_branch" | "strict_linear";

export interface ValidateSessionOptions {
  allow_unresolved_optional_extensions?: boolean;
  allow_unknown_required_extensions?: boolean;
}

export interface ValidationReport {
  valid: boolean;
  spec_version: string;
  session_id: string;
  source_harness: string;
  stream_count: number;
  entry_count: number;
  optional_unknown_extensions: string[];
}

export interface TraverseBranchOptions {
  stream_id?: string;
  apply_context_edits?: boolean;
  follow_logical_parents?: boolean;
}

export interface LowerOptions {
  target_harness: HarnessName;
  strict_lossless?: boolean;
  tunnel_policy?: "auto" | "force" | "disabled" | "never";
  tunnel_encoding?: "json" | "gzip_base64" | "gzip+base64";
  allow_unknown_required_extensions?: boolean;
  dry_run?: boolean;
  created_at?: string;
}

export interface FidelityReport {
  source_harness?: string;
  target_harness?: string;
  lossless: boolean;
  mode?: "semantic_lowered" | "tunneled" | "lossless_native";
  degradations: Array<{
    code: string;
    entry_id?: string;
    stream_id?: string;
    message: string;
  }>;
}

export interface LowerSessionResult {
  session: Record<string, unknown>;
  fidelity_report: FidelityReport;
}

export interface HandoffOptions {
  target_harness?: HarnessName;
  stream_id?: string;
  max_entries?: number;
  include_reasoning?: boolean;
}

export interface RedactOptions {
  redact_secrets?: boolean;
  redact_home_paths?: boolean;
  strip_crypto_reasoning?: boolean;
  strip_raw_origins?: boolean;
}

export interface RedactionSummary {
  pattern_replacements: number;
  crypto_reasoning_stripped: number;
  raw_origins_stripped: number;
  matched_rule_ids: string[];
}

export interface RedactSessionResult {
  session: Record<string, unknown>;
  summary: RedactionSummary;
}

export interface IncompleteTail {
  offset: number;
  buffered_bytes: number;
}

export interface DecodedStreamBatch {
  frames: Array<Record<string, unknown>>;
  incomplete_tail?: IncompleteTail;
}
"#;
