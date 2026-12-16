//! Deterministic cross-harness lowering, tunneling selection, and explicit degradation reporting.

use crate::graph::traverse_active_branch;
use crate::tunnel::pack_tunnel_envelope;
use agent_session_schema::{
    AgentSession, BuiltinCanonicalTool, BuiltinDegradationCode, BuiltinHarness, ContentBlock,
    CustomData, CustomEntry, DegradationCode, DegradationNotice, EntryBase, EntryOrigin, Error,
    ExtensionRegistry, FidelityMode, FidelityReport, HarnessName, HarnessStateMap, ReasoningBlock,
    SessionEntry, TUNNEL_ENVELOPE_CUSTOM_TYPE, TextBlock, TunnelEncoding,
};
use std::collections::BTreeSet;

/// Controls whether non-native structures are tunneled via `agent-session.envelope.v1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum TunnelPolicy {
    /// Tunnel automatically when targeting a tunneling-capable hub (`pi`, `kilo`, `t3code`, or `x-*`).
    #[default]
    Auto,
    /// Require tunneling (refuses with [`StrictLosslessRefusal`](agent_session_schema::ErrorKind::StrictLosslessRefusal) if target lacks tunneling).
    Force,
    /// Disable tunneling and perform explicit semantic lowering even for hub harnesses.
    Disabled,
}

/// Options controlling [`lower_session`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LowerOptions {
    /// Target harness receiving the lowered document.
    pub target_harness: HarnessName,
    /// Tunneling behavior (`Auto`, `Force`, `Disabled`).
    pub tunnel_policy: TunnelPolicy,
    /// Payload encoding when emitting [`agent_session_schema::TunnelEnvelope`].
    pub tunnel_encoding: TunnelEncoding,
    /// Fail with exit code `4` if semantic conversion drops or approximates any construct.
    pub strict_lossless: bool,
    /// Allow proceeding when an active `required: true` extension manifest is unavailable locally.
    pub allow_unknown_required_extensions: bool,
    /// Preview mode: validates and produces report without side effects (pure sans-I/O flag).
    pub dry_run: bool,
    /// Optional RFC 3339 timestamp stamped onto any generated `TunnelEnvelope`.
    pub created_at: Option<String>,
}

impl LowerOptions {
    /// Creates [`LowerOptions`] targeting `target_harness` with `TunnelPolicy::Auto`.
    #[must_use]
    pub fn new(target_harness: HarnessName) -> Self {
        Self {
            target_harness,
            tunnel_policy: TunnelPolicy::Auto,
            tunnel_encoding: TunnelEncoding::GzipBase64,
            strict_lossless: false,
            allow_unknown_required_extensions: false,
            dry_run: false,
            created_at: None,
        }
    }
}

fn target_supports_tunneling(target: &HarnessName, registry: &ExtensionRegistry) -> bool {
    match target {
        HarnessName::Builtin(b) => b.supports_tunneling(),
        HarnessName::Extension(ext) => registry
            .get_manifest(ext.as_str())
            .is_some_and(|m| m.capabilities.supports_tunneling),
        _ => false,
    }
}

fn target_is_linear(target: &HarnessName, registry: &ExtensionRegistry) -> bool {
    match target {
        HarnessName::Builtin(
            BuiltinHarness::Codex
            | BuiltinHarness::Agy
            | BuiltinHarness::Strix
            | BuiltinHarness::Kilo,
        ) => true,
        HarnessName::Builtin(_) => false,
        HarnessName::Extension(ext) => registry.get_manifest(ext.as_str()).is_some_and(|m| {
            matches!(
                m.capabilities.topology,
                agent_session_schema::ExtensionTopology::Linear
            )
        }),
        _ => false,
    }
}

fn lower_blocks_semantic(
    blocks: &[ContentBlock],
    entry_id: &str,
    stream_id: &str,
    target_harness: &HarnessName,
    registry: &ExtensionRegistry,
    degradations: &mut Vec<DegradationNotice>,
) -> Vec<ContentBlock> {
    let mut out = Vec::with_capacity(blocks.len());
    for block in blocks {
        match block {
            ContentBlock::Reasoning(rb) => {
                let had_crypto = rb.signature.is_some()
                    || rb.encrypted_content.is_some()
                    || rb.raw_thinking.is_some();
                if had_crypto {
                    degradations.push(DegradationNotice {
                        code: DegradationCode::Builtin(BuiltinDegradationCode::StrippedCryptoReasoning),
                        entry_id: Some(entry_id.to_owned()),
                        stream_id: Some(stream_id.to_owned()),
                        message: "stripped provider-bound cryptographic reasoning payload for foreign target".to_owned(),
                    });
                }
                let text = rb.text.clone();
                if text.as_ref().is_some_and(|t| !t.is_empty()) {
                    out.push(ContentBlock::Reasoning(ReasoningBlock {
                        text,
                        redacted: if had_crypto { Some(true) } else { rb.redacted },
                        signature: None,
                        encrypted_content: None,
                        provider_metadata: None,
                        raw_thinking: None,
                    }));
                } else if rb.redacted == Some(true) || had_crypto {
                    out.push(ContentBlock::Reasoning(ReasoningBlock {
                        text: Some("[reasoning redacted across harness transfer]".to_owned()),
                        redacted: Some(true),
                        signature: None,
                        encrypted_content: None,
                        provider_metadata: None,
                        raw_thinking: None,
                    }));
                }
            }
            ContentBlock::ToolCall(tc) => {
                if let Some(canon) = &tc.canonical_tool
                    && matches!(canon, agent_session_schema::CanonicalToolName::Extension(_))
                {
                    let has_alias = match target_harness {
                        HarnessName::Extension(ext) => registry
                            .get_manifest(ext.as_str())
                            .and_then(|m| m.tool_aliases.as_ref())
                            .and_then(|ta| ta.canonical_to_native.as_ref())
                            .is_some_and(|map| map.contains_key(canon.as_str())),
                        _ => false,
                    };
                    if !has_alias {
                        degradations.push(DegradationNotice {
                            code: DegradationCode::Builtin(
                                BuiltinDegradationCode::FoldedForeignTool,
                            ),
                            entry_id: Some(entry_id.to_owned()),
                            stream_id: Some(stream_id.to_owned()),
                            message: format!(
                                "folded foreign extension tool '{}' ({}) into descriptive block",
                                tc.name, canon
                            ),
                        });
                        out.push(ContentBlock::Text(TextBlock {
                            text: format!("[folded foreign tool call: {}]", tc.name),
                            synthetic: Some(true),
                            ignored: None,
                        }));
                        continue;
                    }
                }
                out.push(ContentBlock::ToolCall(tc.clone()));
            }
            ContentBlock::ProviderOpaque(po) => {
                degradations.push(DegradationNotice {
                    code: DegradationCode::Builtin(BuiltinDegradationCode::UnmappedCustomEntry),
                    entry_id: Some(entry_id.to_owned()),
                    stream_id: Some(stream_id.to_owned()),
                    message: format!(
                        "folded opaque provider block '{}/{}' for foreign harness '{}'",
                        po.provider, po.native_type, target_harness
                    ),
                });
                out.push(ContentBlock::Text(TextBlock {
                    text: format!(
                        "[opaque provider block: {}/{}]",
                        po.provider, po.native_type
                    ),
                    synthetic: Some(true),
                    ignored: None,
                }));
            }
            other => out.push(other.clone()),
        }
    }
    out
}

/// Lowers or tunnels `session` toward `options.target_harness`, returning the transformed
/// [`AgentSession`] alongside a canonical [`FidelityReport`].
pub fn lower_session(
    session: &AgentSession,
    options: &LowerOptions,
    registry: &ExtensionRegistry,
) -> Result<(AgentSession, FidelityReport), Error> {
    let source = session.session.origin.harness.clone();
    let target = options.target_harness.clone();

    if source == target {
        let mut out = session.clone();
        let report = FidelityReport {
            source_harness: Some(source),
            target_harness: Some(target),
            lossless: true,
            mode: Some(FidelityMode::SameHarness),
            degradations: Vec::new(),
        };
        out.fidelity_report = Some(report.clone());
        return Ok((out, report));
    }

    if !options.allow_unknown_required_extensions
        && let Some(exts) = &session.extensions
    {
        for (ext_id, decl) in exts {
            if ext_id.as_str() == target.as_str() {
                continue;
            }
            if decl.required == Some(true) {
                let resolved = decl
                    .manifest
                    .as_deref()
                    .and_then(|uri| registry.get_manifest(uri))
                    .or_else(|| registry.get_manifest(ext_id.as_str()));
                if resolved.is_none() {
                    return Err(Error::required_extension(
                        "REQUIRED_EXTENSION_UNRESOLVED",
                        format!(
                            "extension '{ext_id}' is marked required: true and cannot be converted cleanly without a registered manifest"
                        ),
                    ));
                }
            }
        }
    }

    let can_tunnel = target_supports_tunneling(&target, registry);
    let should_tunnel = match options.tunnel_policy {
        TunnelPolicy::Auto => can_tunnel,
        TunnelPolicy::Force => {
            if !can_tunnel {
                return Err(Error::strict_lossless(
                    "TARGET_NO_TUNNEL_SUPPORT",
                    format!(
                        "target harness '{target}' does not support lossless TunnelEnvelope storage"
                    ),
                ));
            }
            true
        }
        TunnelPolicy::Disabled => false,
    };

    if should_tunnel {
        let envelope =
            pack_tunnel_envelope(session, options.tunnel_encoding, options.created_at.clone())?;
        let mut out = session.clone();
        let main_stream_id = out
            .streams
            .first()
            .map_or_else(|| "main".to_owned(), |s| s.id.clone());
        let next_seq = out
            .entries
            .iter()
            .map(|e| e.base().seq)
            .max()
            .map_or(0, |s| s + 1);
        let parent_id = out.entries.last().map(|e| e.base().id.clone());
        let ts = options
            .created_at
            .clone()
            .unwrap_or_else(|| out.session.created_at.clone());

        out.entries.push(SessionEntry::Custom(CustomEntry {
            base: EntryBase {
                id: format!("tunnel-{next_seq}"),
                stream_id: main_stream_id,
                seq: next_seq,
                parent_id,
                logical_parent_id: None,
                timestamp: ts,
                completed_at: None,
                origin: EntryOrigin {
                    harness: target.clone(),
                    native_id: None,
                    native_type: Some(TUNNEL_ENVELOPE_CUSTOM_TYPE.to_owned()),
                    native_stream_id: None,
                    native_seq: None,
                    raw: None,
                    raw_protobuf_b64: None,
                    extra_fields: None,
                },
                annotations: None,
            },
            custom_type: TUNNEL_ENVELOPE_CUSTOM_TYPE.to_owned(),
            participates_in_context: false,
            display: Some(false),
            content: None,
            data: Some(CustomData::Tunnel(Box::new(envelope))),
        }));

        let report = FidelityReport {
            source_harness: Some(source),
            target_harness: Some(target),
            lossless: true,
            mode: Some(FidelityMode::Tunneled),
            degradations: Vec::new(),
        };
        out.fidelity_report = Some(report.clone());
        return Ok((out, report));
    }

    let mut degradations = Vec::new();
    let mut out = session.clone();

    if let Some(artifacts) = &out.artifacts
        && !artifacts.is_empty()
    {
        degradations.push(DegradationNotice {
            code: DegradationCode::Builtin(BuiltinDegradationCode::OmittedSidecarArtifact),
            entry_id: None,
            stream_id: None,
            message: format!(
                "omitted {} sidecar artifact(s) unavailable natively in '{}'",
                artifacts.len(),
                target
            ),
        });
        out.artifacts = None;
    }

    let linear_target = target_is_linear(&target, registry);
    let active_branch = traverse_active_branch(&out, None, true, false)?;
    let active_ids: BTreeSet<String> = active_branch
        .entries
        .iter()
        .map(|e| e.base().id.clone())
        .collect();

    if linear_target && out.entries.len() > active_ids.len() {
        degradations.push(DegradationNotice {
            code: DegradationCode::Builtin(BuiltinDegradationCode::FlattenedInactiveBranch),
            entry_id: None,
            stream_id: Some(active_branch.stream.id.clone()),
            message: format!(
                "flattened {} non-active branch entries to match linear target '{}'",
                out.entries.len() - active_ids.len(),
                target
            ),
        });
        out.streams.retain(|s| s.id == active_branch.stream.id);
    }

    let source_entries = if linear_target {
        active_branch.entries
    } else {
        out.entries.clone()
    };

    let mut lowered_entries = Vec::with_capacity(source_entries.len());
    for mut entry in source_entries {
        let eid = entry.base().id.clone();
        let sid = entry.base().stream_id.clone();
        match &mut entry {
            SessionEntry::UserMessage(u) => {
                u.content = lower_blocks_semantic(
                    &u.content,
                    &eid,
                    &sid,
                    &target,
                    registry,
                    &mut degradations,
                );
            }
            SessionEntry::AssistantMessage(a) => {
                a.content = lower_blocks_semantic(
                    &a.content,
                    &eid,
                    &sid,
                    &target,
                    registry,
                    &mut degradations,
                );
            }
            SessionEntry::ToolExecution(t) => {
                if let Some(canon) = &t.canonical_tool
                    && matches!(canon, agent_session_schema::CanonicalToolName::Extension(_))
                {
                    degradations.push(DegradationNotice {
                        code: DegradationCode::Builtin(BuiltinDegradationCode::FoldedForeignTool),
                        entry_id: Some(eid.clone()),
                        stream_id: Some(sid.clone()),
                        message: format!(
                            "tool execution '{}' ({}) has no native equivalent on '{}'",
                            t.tool_name, canon, target
                        ),
                    });
                    t.canonical_tool = Some(agent_session_schema::CanonicalToolName::Builtin(
                        BuiltinCanonicalTool::Custom,
                    ));
                }
                if let Some(blocks) = &t.content {
                    t.content = Some(lower_blocks_semantic(
                        blocks,
                        &eid,
                        &sid,
                        &target,
                        registry,
                        &mut degradations,
                    ));
                }
            }
            SessionEntry::ContextEdit(_) => {
                if target != HarnessName::Builtin(BuiltinHarness::Pi) {
                    degradations.push(DegradationNotice {
                        code: DegradationCode::Builtin(BuiltinDegradationCode::DroppedContextEdit),
                        entry_id: Some(eid),
                        stream_id: Some(sid),
                        message: format!(
                            "context_edit overlay is unsupported natively by '{target}'"
                        ),
                    });
                    continue;
                }
            }
            SessionEntry::PermissionEvent(p) => {
                if p.user_deny_instruction.is_some() || p.scope.is_some() {
                    degradations.push(DegradationNotice {
                        code: DegradationCode::Builtin(
                            BuiltinDegradationCode::DowngradedPermissionGrant,
                        ),
                        entry_id: Some(eid),
                        stream_id: Some(sid),
                        message: format!(
                            "permission scope/instruction approximated for '{target}'"
                        ),
                    });
                }
            }
            SessionEntry::Compaction(c) => {
                if c.first_kept_entry_id.is_some() || c.replacement_entries.is_some() {
                    degradations.push(DegradationNotice {
                        code: DegradationCode::Builtin(
                            BuiltinDegradationCode::ApproximatedCompactionBoundary,
                        ),
                        entry_id: Some(eid),
                        stream_id: Some(sid),
                        message: format!(
                            "compaction boundary metadata approximated for '{target}'"
                        ),
                    });
                }
            }
            SessionEntry::Custom(c) if c.custom_type != TUNNEL_ENVELOPE_CUSTOM_TYPE => {
                degradations.push(DegradationNotice {
                    code: DegradationCode::Builtin(BuiltinDegradationCode::UnmappedCustomEntry),
                    entry_id: Some(eid),
                    stream_id: Some(sid),
                    message: format!(
                        "custom entry '{}' omitted or unmapped for foreign target '{}'",
                        c.custom_type, target
                    ),
                });
                if !c.participates_in_context {
                    continue;
                }
            }
            _ => {}
        }
        lowered_entries.push(entry);
    }

    out.entries = lowered_entries;
    if out.harness_state.is_some() {
        out.harness_state = Some(HarnessStateMap::default());
    }

    let lossless = degradations.is_empty();
    let report = FidelityReport {
        source_harness: Some(source),
        target_harness: Some(target),
        lossless,
        mode: Some(FidelityMode::SemanticLowered),
        degradations,
    };
    out.fidelity_report = Some(report.clone());

    if options.strict_lossless && !lossless {
        return Err(Error::strict_lossless(
            "STRICT_LOSSLESS_REFUSAL",
            format!(
                "lowering to '{}' incurred {} degradation(s) under strict lossless mode",
                options.target_harness,
                report.degradations.len()
            ),
        ));
    }

    Ok((out, report))
}
