//! Unified sans-I/O codec dispatch across all 7 built-in harness payload bundles.

use crate::agy::{AgyNativeBundle, decode_agy, encode_agy};
use crate::claude_code::{decode_claude_code, encode_claude_code};
use crate::codex::{decode_codex, encode_codex};
use crate::kilo::{KiloNativeBundle, decode_kilo, encode_kilo};
use crate::pi::{decode_pi, encode_pi};
use crate::strix::{StrixNativeBundle, decode_strix, encode_strix};
use crate::t3code::{T3CodeNativeBundle, decode_t3code, encode_t3code};
use crate::types::{
    ClaudeCodeNativeBundle, CodecDecodeOutput, CodecEncodeOutput, CodexNativeBundle, PiNativeBundle,
};
use agent_session_core::LowerOptions;
use agent_session_schema::{
    AgentSession, BuiltinHarness, Error, ExtensionRegistry, HarnessName, ResourceLimits,
};
use serde::{Deserialize, Serialize};

/// Tagged union of in-memory native session bundles across all 7 built-in harnesses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "harness", rename_all = "kebab-case")]
#[non_exhaustive]
pub enum NativeSessionPayload {
    /// OpenAI Codex rollout bundle.
    Codex(CodexNativeBundle),
    /// Anthropic Claude Code JSONL DAG bundle.
    ClaudeCode(ClaudeCodeNativeBundle),
    /// Pi JSONL session bundle.
    Pi(PiNativeBundle),
    /// Google Antigravity Protobuf + brain artifact bundle.
    Agy(AgyNativeBundle),
    /// T3 Code SQLite CQRS bundle.
    T3Code(T3CodeNativeBundle),
    /// Strix SQLite + coordinator snapshot bundle.
    Strix(StrixNativeBundle),
    /// Kilo Code V1+V2 SQLite bundle.
    Kilo(KiloNativeBundle),
}

impl NativeSessionPayload {
    /// Returns the canonical [`HarnessName`] associated with this payload variant.
    #[must_use]
    pub fn harness_name(&self) -> HarnessName {
        HarnessName::Builtin(self.builtin_harness())
    }

    /// Returns the underlying [`BuiltinHarness`] variant.
    #[must_use]
    pub const fn builtin_harness(&self) -> BuiltinHarness {
        match self {
            Self::Codex(_) => BuiltinHarness::Codex,
            Self::ClaudeCode(_) => BuiltinHarness::ClaudeCode,
            Self::Pi(_) => BuiltinHarness::Pi,
            Self::Agy(_) => BuiltinHarness::Agy,
            Self::T3Code(_) => BuiltinHarness::T3Code,
            Self::Strix(_) => BuiltinHarness::Strix,
            Self::Kilo(_) => BuiltinHarness::Kilo,
        }
    }
}

/// Decodes any built-in [`NativeSessionPayload`] into a canonical [`AgentSession`].
pub fn decode_native(
    payload: &NativeSessionPayload,
    limits: &ResourceLimits,
) -> Result<CodecDecodeOutput, Error> {
    match payload {
        NativeSessionPayload::Codex(b) => decode_codex(b, limits),
        NativeSessionPayload::ClaudeCode(b) => decode_claude_code(b, limits),
        NativeSessionPayload::Pi(b) => decode_pi(b, limits),
        NativeSessionPayload::Agy(b) => decode_agy(b, limits),
        NativeSessionPayload::T3Code(b) => decode_t3code(b, limits),
        NativeSessionPayload::Strix(b) => decode_strix(b, limits),
        NativeSessionPayload::Kilo(b) => decode_kilo(b, limits),
    }
}

/// Encodes a canonical [`AgentSession`] into a target [`BuiltinHarness`] [`NativeSessionPayload`].
pub fn encode_native(
    session: &AgentSession,
    target: BuiltinHarness,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<NativeSessionPayload>, Error> {
    let wrap = |out: CodecEncodeOutput<NativeSessionPayload>| out;
    match target {
        BuiltinHarness::Codex => {
            let res = encode_codex(session, options, registry, limits)?;
            Ok(wrap(CodecEncodeOutput {
                native: NativeSessionPayload::Codex(res.native),
                fidelity_report: res.fidelity_report,
            }))
        }
        BuiltinHarness::ClaudeCode => {
            let res = encode_claude_code(session, options, registry, limits)?;
            Ok(wrap(CodecEncodeOutput {
                native: NativeSessionPayload::ClaudeCode(res.native),
                fidelity_report: res.fidelity_report,
            }))
        }
        BuiltinHarness::Pi => {
            let res = encode_pi(session, options, registry, limits)?;
            Ok(wrap(CodecEncodeOutput {
                native: NativeSessionPayload::Pi(res.native),
                fidelity_report: res.fidelity_report,
            }))
        }
        BuiltinHarness::Agy => {
            let res = encode_agy(session, options, registry, limits)?;
            Ok(wrap(CodecEncodeOutput {
                native: NativeSessionPayload::Agy(res.native),
                fidelity_report: res.fidelity_report,
            }))
        }
        BuiltinHarness::T3Code => {
            let res = encode_t3code(session, options, registry, limits)?;
            Ok(wrap(CodecEncodeOutput {
                native: NativeSessionPayload::T3Code(res.native),
                fidelity_report: res.fidelity_report,
            }))
        }
        BuiltinHarness::Strix => {
            let res = encode_strix(session, options, registry, limits)?;
            Ok(wrap(CodecEncodeOutput {
                native: NativeSessionPayload::Strix(res.native),
                fidelity_report: res.fidelity_report,
            }))
        }
        BuiltinHarness::Kilo => {
            let res = encode_kilo(session, options, registry, limits)?;
            Ok(wrap(CodecEncodeOutput {
                native: NativeSessionPayload::Kilo(res.native),
                fidelity_report: res.fidelity_report,
            }))
        }
        _ => Err(Error::validation(
            "UNSUPPORTED_TARGET_HARNESS",
            format!(
                "native codec dispatch only supports the 7 built-in harnesses (got '{}')",
                target.as_str()
            ),
        )),
    }
}

/// Converts directly between any two built-in [`NativeSessionPayload`] representations via the
/// canonical IR (automatically unwrapping tunneled envelopes or lowering cleanly per `options`).
pub fn convert_native(
    payload: &NativeSessionPayload,
    target: BuiltinHarness,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<CodecEncodeOutput<NativeSessionPayload>, Error> {
    let decoded = decode_native(payload, limits)?;
    encode_native(&decoded.session, target, options, registry, limits)
}
