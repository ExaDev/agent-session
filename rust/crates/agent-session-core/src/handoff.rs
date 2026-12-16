//! Structured cross-harness session handoff extraction.

use crate::graph::traverse_active_branch;
use crate::lowering::{LowerOptions, TunnelPolicy, lower_session};
use agent_session_schema::{
    AgentSession, CheckpointFileChange, DegradationNotice, Error, ExtensionRegistry, HarnessName,
    PlanEntry, SessionEntry,
};
use serde::{Deserialize, Serialize};

/// Options configuring [`build_handoff`].
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct HandoffOptions {
    /// Optional target harness for predicting [`DegradationNotice`]s under semantic lowering.
    pub target_harness: Option<HarnessName>,
    /// Stream ID to summarize (defaults to session active stream / main).
    pub stream_id: Option<String>,
    /// Maximum trailing branch entries included in `recent_entries`.
    pub max_entries: usize,
    /// When `true`, omits raw cryptographic fields while keeping plain reasoning summaries.
    pub include_reasoning: bool,
}

impl Default for HandoffOptions {
    fn default() -> Self {
        Self {
            target_harness: None,
            stream_id: None,
            max_entries: 16,
            include_reasoning: false,
        }
    }
}

/// Condensed cross-harness transfer summary produced by [`build_handoff`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandoffBundle {
    /// Canonical session identifier.
    pub session_id: String,
    /// Session title if present.
    pub title: Option<String>,
    /// Workspace working directory.
    pub cwd: String,
    /// Originating harness identifier.
    pub source_harness: HarnessName,
    /// Summarized stream identifier.
    pub stream_id: String,
    /// Active leaf entry identifier in `stream_id`.
    pub active_leaf_id: Option<String>,
    /// Latest implementation plan along the active branch if present.
    pub latest_plan: Option<PlanEntry>,
    /// Checkpoint file deltas recorded along the branch.
    pub file_changes: Vec<CheckpointFileChange>,
    /// Recent budgeted entries along the active branch.
    pub recent_entries: Vec<SessionEntry>,
    /// Predicted semantic degradations when targeting `HandoffOptions::target_harness`.
    pub predicted_degradations: Vec<DegradationNotice>,
}

/// Builds a target-budgeted structured handoff bundle over the active branch.
pub fn build_handoff(
    session: &AgentSession,
    options: &HandoffOptions,
    registry: &ExtensionRegistry,
) -> Result<HandoffBundle, Error> {
    let view = traverse_active_branch(session, options.stream_id.as_deref(), true, false)?;

    let mut latest_plan: Option<PlanEntry> = None;
    let mut file_changes: Vec<CheckpointFileChange> = Vec::new();
    for entry in &view.entries {
        match entry {
            SessionEntry::Plan(p) => latest_plan = Some(p.clone()),
            SessionEntry::Checkpoint(cp) => {
                if let Some(files) = &cp.files {
                    file_changes.extend(files.clone());
                }
            }
            _ => {}
        }
    }

    let limit = options.max_entries;
    let total = view.entries.len();
    let tail_start = total.saturating_sub(limit);
    let mut recent_entries: Vec<SessionEntry> = view.entries[tail_start..].to_vec();

    if !options.include_reasoning {
        for entry in &mut recent_entries {
            if let SessionEntry::AssistantMessage(msg) = entry {
                msg.content
                    .retain(|b| !matches!(b, agent_session_schema::ContentBlock::Reasoning(_)));
            }
        }
    }

    let predicted_degradations = if let Some(target) = &options.target_harness {
        let mut lower_opts = LowerOptions::new(target.clone());
        lower_opts.tunnel_policy = TunnelPolicy::Disabled;
        lower_opts.allow_unknown_required_extensions = true;
        let (_, report) = lower_session(session, &lower_opts, registry)?;
        report.degradations
    } else {
        Vec::new()
    };

    Ok(HandoffBundle {
        session_id: session.session.id.clone(),
        title: session.session.title.clone(),
        cwd: session.session.workspace.cwd.clone(),
        source_harness: session.session.origin.harness.clone(),
        stream_id: view.stream.id.clone(),
        active_leaf_id: view
            .stream
            .active_leaf_id
            .clone()
            .or_else(|| view.entries.last().map(|e| e.base().id.clone())),
        latest_plan,
        file_changes,
        recent_entries,
        predicted_degradations,
    })
}
