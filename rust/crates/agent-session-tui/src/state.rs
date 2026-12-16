//! Pure deterministic TUI application state machine and workflow controller built strictly over
//! [`agent_session::Engine`].

use agent_session::{
    ActiveBranchView, AgentSession, CancellationToken, ConvertOptions, DegradationNotice,
    DiscoveredSession, Engine, Error, HarnessName, PeerTarget, RedactOptions, SessionEntry,
    SyncOptions,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Synchronized top-level navigation views mandated by `ARCHITECTURE.md` Section 6.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[non_exhaustive]
pub enum ViewTab {
    /// Unified cross-harness session & `agent-shim` identity browser with Trilean filtering.
    #[default]
    Browser,
    /// Interactive stream hierarchy & `parent_id`/`logical_parent_id` DAG timeline explorer.
    Explorer,
    /// Normalized canonical IR vs raw wire/provenance & `FidelityReport` degradation inspector.
    Inspector,
    /// Dry-run preview & explicit user-confirmed convert/sync/rollback mutation workflow.
    Workflow,
}

impl ViewTab {
    /// Returns the index (`0..=3`) of this view tab.
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Browser => 0,
            Self::Explorer => 1,
            Self::Inspector => 2,
            Self::Workflow => 3,
        }
    }

    /// Returns the next tab when cycling with `Tab`.
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Browser => Self::Explorer,
            Self::Explorer => Self::Inspector,
            Self::Inspector => Self::Workflow,
            Self::Workflow => Self::Browser,
        }
    }
}

/// Discovered native session row enriched with optional metadata decoded safely via [`Engine`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummaryRow {
    /// Raw discovery metadata (`harness`, `native_session_id`, `path`, `identity_id`, etc.).
    pub discovered: DiscoveredSession,
    /// Canonical `session.id` when session header could be decoded.
    pub canonical_id: Option<String>,
    /// Optional human session title.
    pub title: Option<String>,
    /// Workspace working directory recorded on the session.
    pub cwd: Option<String>,
    /// Count of declared execution streams.
    pub stream_count: usize,
    /// Total normalized entry count.
    pub entry_count: usize,
    /// Maximum compaction epoch / count observed across cursors and compaction entries.
    pub compaction_epochs: u64,
    /// Number of peer harnesses tracked in `session.sync_cursors`.
    pub sync_peer_count: usize,
    /// Non-fatal decode diagnostic if reading native storage failed.
    pub decode_error: Option<String>,
}

/// Concrete mutating action staged inside a dry-run [`WorkflowPreview`] awaiting confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum WorkflowKind {
    /// Convert the currently selected native session into a target harness path.
    Convert {
        /// Destination harness name.
        target_harness: HarnessName,
        /// Destination native or canonical file path.
        target_path: PathBuf,
        /// Whether to apply privacy redaction before writing.
        redact: bool,
        /// Whether to enforce strict lossless fidelity (`lossless == true`).
        strict: bool,
    },
    /// Execute a multi-harness delta synchronization batch across `peers`.
    Sync {
        /// Bound peer targets participating in bidirectional delta sync.
        peers: Vec<PeerTarget>,
        /// Optional canonical hub document path.
        canonical_path: Option<PathBuf>,
    },
    /// Restore native targets deterministically from an existing backup journal.
    Rollback {
        /// Target backup journal identifier.
        backup_id: String,
        /// Override external-drift check if `true`.
        force: bool,
    },
}

/// Dry-run confirmation state detailing exact target paths, backups, and predicted degradations.
#[derive(Debug, Clone, PartialEq)]
pub struct WorkflowPreview {
    /// Concrete pending operation descriptor.
    pub kind: WorkflowKind,
    /// Exact files or stores that will be created/updated on confirmation.
    pub planned_files: Vec<PathBuf>,
    /// Human-readable description of pre-mutation backup / verification status.
    pub backup_summary: String,
    /// Predicted conversion or sync semantic degradations.
    pub degradations: Vec<DegradationNotice>,
    /// True when zero semantic degradations were predicted.
    pub lossless: bool,
    /// True after the user confirmed and the mutation completed cleanly.
    pub confirmed: bool,
    /// Final execution summary populated after confirmation.
    pub applied_summary: Option<String>,
}

/// Deterministic interactive TUI state and controller operating strictly via [`Engine`].
#[derive(Debug)]
pub struct AppState {
    engine: Engine,
    /// Currently selected top-level view tab.
    pub active_tab: ViewTab,
    /// All discovered session summaries.
    pub sessions: Vec<SessionSummaryRow>,
    /// Indices into `sessions` passing the active text or `trilean` JSON filter.
    pub filtered_indices: Vec<usize>,
    /// Index into `filtered_indices` highlighting the active session row.
    pub selected_session: usize,
    /// Full decoded canonical document for the currently inspected session.
    pub loaded_session: Option<AgentSession>,
    /// Resolved active branch view for the currently loaded session.
    pub active_branch: Option<ActiveBranchView>,
    /// Selected entry index inside Explorer / Inspector views.
    pub selected_entry: usize,
    /// Active text substring or JSON `trilean` filter expression (`{...}`).
    pub filter_input: String,
    /// True while typing into the filter bar (`/`).
    pub filter_editing: bool,
    /// Non-fatal parse/evaluation diagnostic if a JSON `trilean` predicate failed.
    pub filter_error: Option<String>,
    /// Active dry-run workflow modal awaiting `[y]` confirm or `[Esc]` cancel.
    pub workflow_modal: Option<WorkflowPreview>,
    /// Bottom status line displayed across all views.
    pub status_line: String,
    /// Set to `true` when the user quits cleanly (`q`).
    pub should_quit: bool,
    decoded_cache: BTreeMap<usize, AgentSession>,
}

impl AppState {
    /// Constructs a new [`AppState`] backed by `engine`, initially empty until [`AppState::refresh_sessions`].
    #[must_use]
    pub fn new(engine: Engine) -> Self {
        Self {
            engine,
            active_tab: ViewTab::Browser,
            sessions: Vec::new(),
            filtered_indices: Vec::new(),
            selected_session: 0,
            loaded_session: None,
            active_branch: None,
            selected_entry: 0,
            filter_input: String::new(),
            filter_editing: false,
            filter_error: None,
            workflow_modal: None,
            status_line: "Read-only browse mode active. Press [1-4] tabs, [/] filter, [q] quit."
                .to_owned(),
            should_quit: false,
            decoded_cache: BTreeMap::new(),
        }
    }

    /// Returns a shared reference to the underlying facade [`Engine`].
    #[must_use]
    pub const fn engine(&self) -> &Engine {
        &self.engine
    }

    /// Discovers all live sessions across configured harness roots and refreshes metadata caches.
    pub fn refresh_sessions(&mut self) -> Result<(), Error> {
        let discovered = self.engine.discover_sessions(None)?;
        self.sessions.clear();
        self.decoded_cache.clear();

        for (idx, item) in discovered.into_iter().enumerate() {
            let mut row = SessionSummaryRow {
                canonical_id: None,
                title: None,
                cwd: None,
                stream_count: 0,
                entry_count: 0,
                compaction_epochs: 0,
                sync_peer_count: 0,
                decode_error: None,
                discovered: item.clone(),
            };
            match self.engine.read_native_path(&item.harness, &item.path) {
                Ok(decoded) => {
                    let s = decoded.session;
                    row.canonical_id = Some(s.session.id.clone());
                    row.title = s.session.title.clone();
                    row.cwd = Some(s.session.workspace.cwd.clone());
                    row.stream_count = s.streams.len();
                    row.entry_count = s.entries.len();
                    let entry_compactions = s
                        .entries
                        .iter()
                        .filter(|e| matches!(e, SessionEntry::Compaction(_)))
                        .count() as u64;
                    let cursor_epochs = s
                        .session
                        .sync_cursors
                        .as_ref()
                        .map(|m| {
                            m.values()
                                .filter_map(|c| c.compaction_epoch)
                                .max()
                                .unwrap_or(0)
                        })
                        .unwrap_or(0);
                    row.compaction_epochs = entry_compactions.max(cursor_epochs);
                    row.sync_peer_count = s.session.sync_cursors.as_ref().map_or(0, BTreeMap::len);
                    self.decoded_cache.insert(idx, s);
                }
                Err(err) => {
                    row.decode_error = Some(err.message);
                }
            }
            self.sessions.push(row);
        }

        self.apply_filter();
        if !self.filtered_indices.is_empty() {
            self.load_selected_session()?;
        } else {
            self.loaded_session = None;
            self.active_branch = None;
            self.selected_entry = 0;
        }
        self.status_line = format!("Discovered {} session(s).", self.sessions.len());
        Ok(())
    }

    /// Evaluates [`AppState::filter_input`] as either a case-insensitive text query or a JSON
    /// `trilean` predicate via [`Engine::filter_entries`] when starting with `{`.
    pub fn apply_filter(&mut self) {
        self.filter_error = None;
        let trimmed = self.filter_input.trim();
        if trimmed.is_empty() {
            self.filtered_indices = (0..self.sessions.len()).collect();
            if self.selected_session >= self.filtered_indices.len() {
                self.selected_session = 0;
            }
            return;
        }

        if trimmed.starts_with('{') {
            match serde_json::from_str::<Value>(trimmed) {
                Ok(pred) => {
                    let mut next = Vec::new();
                    for idx in 0..self.sessions.len() {
                        if let Some(session) = self.decoded_cache.get(&idx) {
                            match self.engine.filter_entries(&session.entries, &pred) {
                                Ok(matched) => {
                                    if !matched.is_empty() {
                                        next.push(idx);
                                    }
                                }
                                Err(err) => {
                                    self.filter_error = Some(err.message);
                                    self.filtered_indices.clear();
                                    self.selected_session = 0;
                                    return;
                                }
                            }
                        }
                    }
                    self.filtered_indices = next;
                }
                Err(err) => {
                    self.filter_error = Some(format!("Invalid Trilean JSON: {err}"));
                    self.filtered_indices.clear();
                }
            }
            if self.selected_session >= self.filtered_indices.len() {
                self.selected_session = 0;
            }
            return;
        }

        let needle = trimmed.to_lowercase();
        self.filtered_indices = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(idx, row)| {
                let matches = row
                    .discovered
                    .harness
                    .as_str()
                    .to_lowercase()
                    .contains(&needle)
                    || row
                        .discovered
                        .native_session_id
                        .to_lowercase()
                        .contains(&needle)
                    || row
                        .canonical_id
                        .as_deref()
                        .is_some_and(|s| s.to_lowercase().contains(&needle))
                    || row
                        .discovered
                        .identity_id
                        .as_deref()
                        .is_some_and(|s| s.to_lowercase().contains(&needle))
                    || row
                        .title
                        .as_deref()
                        .is_some_and(|s| s.to_lowercase().contains(&needle))
                    || row
                        .cwd
                        .as_deref()
                        .is_some_and(|s| s.to_lowercase().contains(&needle))
                    || row
                        .discovered
                        .path
                        .to_string_lossy()
                        .to_lowercase()
                        .contains(&needle);
                matches.then_some(idx)
            })
            .collect();

        if self.selected_session >= self.filtered_indices.len() {
            self.selected_session = 0;
        }
    }

    /// Loads the currently highlighted session row into [`AppState::loaded_session`] and computes
    /// [`AppState::active_branch`] cleanly.
    pub fn load_selected_session(&mut self) -> Result<(), Error> {
        let Some(&raw_idx) = self.filtered_indices.get(self.selected_session) else {
            self.loaded_session = None;
            self.active_branch = None;
            self.selected_entry = 0;
            return Ok(());
        };
        let session = if let Some(cached) = self.decoded_cache.get(&raw_idx) {
            cached.clone()
        } else {
            let row = &self.sessions[raw_idx];
            let decoded = self
                .engine
                .read_native_path(&row.discovered.harness, &row.discovered.path)?;
            self.decoded_cache.insert(raw_idx, decoded.session.clone());
            decoded.session
        };
        let branch = if session.entries.is_empty() {
            None
        } else {
            Some(
                self.engine
                    .traverse_active_branch(&session, None, true, true)?,
            )
        };
        self.loaded_session = Some(session);
        self.active_branch = branch;
        self.selected_entry = 0;
        Ok(())
    }

    fn load_selected_session_if_needed(&mut self) -> Result<(), Error> {
        if self.loaded_session.is_none() && !self.filtered_indices.is_empty() {
            self.load_selected_session()?;
        }
        Ok(())
    }

    /// Returns a reference to the currently selected [`SessionSummaryRow`], if any.
    #[must_use]
    pub fn current_row(&self) -> Option<&SessionSummaryRow> {
        let raw_idx = *self.filtered_indices.get(self.selected_session)?;
        self.sessions.get(raw_idx)
    }

    /// Returns entries currently visible in Explorer / Inspector views (`active_branch` entries or
    /// fallback `loaded_session.entries`).
    #[must_use]
    pub fn visible_entries(&self) -> &[SessionEntry] {
        if let Some(branch) = &self.active_branch {
            return &branch.entries;
        }
        self.loaded_session
            .as_ref()
            .map_or(&[], |s| s.entries.as_slice())
    }

    /// Returns the currently highlighted [`SessionEntry`] in Explorer / Inspector views, if any.
    #[must_use]
    pub fn current_entry(&self) -> Option<&SessionEntry> {
        self.visible_entries().get(self.selected_entry)
    }

    /// Runs a non-mutating `dry_run: true` conversion preview and opens the Workflow confirmation modal.
    pub fn open_convert_preview(
        &mut self,
        target_harness: HarnessName,
        target_path: PathBuf,
        redact: bool,
        strict: bool,
    ) -> Result<(), Error> {
        let Some(row) = self.current_row().cloned() else {
            return Err(Error::validation(
                "NO_SESSION_SELECTED",
                "select a discovered session before opening a conversion preview",
            ));
        };

        let mut opts = ConvertOptions::new(target_harness.clone());
        opts.dry_run = true;
        opts.strict_lossless = strict;
        if redact {
            opts.redact_options = Some(RedactOptions::default());
        }

        let preview_out = self.engine.convert_native_path(
            &row.discovered.harness,
            &row.discovered.path,
            Some(&target_path),
            &opts,
        )?;

        let planned_files = preview_out
            .write_outcome
            .as_ref()
            .map(|w| w.target_paths.clone())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| vec![target_path.clone()]);
        let degradations = preview_out
            .write_outcome
            .as_ref()
            .map(|w| w.fidelity_report.degradations.clone())
            .or_else(|| {
                preview_out
                    .canonical_session
                    .fidelity_report
                    .as_ref()
                    .map(|f| f.degradations.clone())
            })
            .unwrap_or_default();
        let lossless = preview_out
            .write_outcome
            .as_ref()
            .map_or(degradations.is_empty(), |w| w.fidelity_report.lossless);

        let backup_summary = format!(
            "Atomic pre-mutation backup bundle under {} for {} target path(s).",
            self.engine.state_root().display(),
            planned_files.len()
        );

        self.workflow_modal = Some(WorkflowPreview {
            kind: WorkflowKind::Convert {
                target_harness,
                target_path,
                redact,
                strict,
            },
            planned_files,
            backup_summary,
            degradations,
            lossless,
            confirmed: false,
            applied_summary: None,
        });
        self.active_tab = ViewTab::Workflow;
        self.status_line =
            "Dry-run conversion preview ready. Press [y] to apply or [Esc] to cancel.".to_owned();
        Ok(())
    }

    /// Runs a non-mutating `dry_run: true` delta synchronization sweep and opens the Workflow modal.
    pub fn open_sync_preview(
        &mut self,
        canonical_path: Option<PathBuf>,
        peers: Vec<PeerTarget>,
    ) -> Result<(), Error> {
        let mut sync_opts = SyncOptions::default();
        sync_opts.dry_run = true;
        let cancel = CancellationToken::new();
        let report =
            self.engine
                .sync_once(canonical_path.as_deref(), None, &peers, &sync_opts, &cancel)?;

        let mut planned_files: Vec<PathBuf> = peers
            .iter()
            .filter(|p| report.projected_targets.contains(&p.harness))
            .map(|p| p.path.clone())
            .collect();
        if planned_files.is_empty() && !report.plan_noop {
            planned_files.extend(peers.iter().map(|p| p.path.clone()));
        }
        if let Some(cp) = &canonical_path
            && !report.plan_noop
        {
            planned_files.push(cp.clone());
        }
        let degradations = report
            .canonical_session
            .fidelity_report
            .as_ref()
            .map(|f| f.degradations.clone())
            .unwrap_or_default();
        let lossless = degradations.is_empty();
        let backup_summary = format!(
            "Dry-run sync plan (noop={}, ingested={}, echoes_suppressed={}); batch backup under {}.",
            report.plan_noop,
            report.ingested_entries,
            report.echoed_suppressed,
            self.engine.state_root().display(),
        );

        self.workflow_modal = Some(WorkflowPreview {
            kind: WorkflowKind::Sync {
                peers,
                canonical_path,
            },
            planned_files,
            backup_summary,
            degradations,
            lossless,
            confirmed: false,
            applied_summary: None,
        });
        self.active_tab = ViewTab::Workflow;
        self.status_line =
            "Dry-run sync preview ready. Press [y] to apply or [Esc] to cancel.".to_owned();
        Ok(())
    }

    /// Verifies `backup_id` checksum integrity cleanly and opens a rollback confirmation modal.
    pub fn open_rollback_preview(&mut self, backup_id: String, force: bool) -> Result<(), Error> {
        let verification = self.engine.verify_backup(&backup_id)?;
        if !verification.intact {
            return Err(Error::integrity(
                "BACKUP_VERIFICATION_FAILED",
                format!("backup '{backup_id}' failed integrity verification"),
            ));
        }
        let record = self
            .engine
            .list_backups(None)?
            .into_iter()
            .find(|b| b.backup_id == backup_id)
            .ok_or_else(|| {
                Error::validation(
                    "BACKUP_NOT_FOUND",
                    format!("backup journal '{backup_id}' not found"),
                )
            })?;
        let planned_files: Vec<PathBuf> = record
            .targets
            .into_iter()
            .map(|t| t.original_path)
            .collect();
        let backup_summary = format!(
            "Backup '{backup_id}' integrity verified ({} target(s), force={force}).",
            verification.verified_targets
        );

        self.workflow_modal = Some(WorkflowPreview {
            kind: WorkflowKind::Rollback { backup_id, force },
            planned_files,
            backup_summary,
            degradations: Vec::new(),
            lossless: true,
            confirmed: false,
            applied_summary: None,
        });
        self.active_tab = ViewTab::Workflow;
        self.status_line =
            "Rollback preview verified. Press [y] to restore or [Esc] to cancel.".to_owned();
        Ok(())
    }

    /// Applies the currently open [`WorkflowPreview`] mutation after explicit user confirmation.
    pub fn confirm_workflow(&mut self) -> Result<String, Error> {
        let Some(mut preview) = self.workflow_modal.take() else {
            return Err(Error::validation(
                "NO_WORKFLOW_PREVIEW",
                "no active guided workflow preview awaiting confirmation",
            ));
        };

        let result_msg = match &preview.kind {
            WorkflowKind::Convert {
                target_harness,
                target_path,
                redact,
                strict,
            } => {
                let row = self.current_row().cloned().ok_or_else(|| {
                    Error::validation(
                        "NO_SESSION_SELECTED",
                        "selected session disappeared before workflow confirmation",
                    )
                })?;
                let mut opts = ConvertOptions::new(target_harness.clone());
                opts.dry_run = false;
                opts.strict_lossless = *strict;
                if *redact {
                    opts.redact_options = Some(RedactOptions::default());
                }
                let out = self.engine.convert_native_path(
                    &row.discovered.harness,
                    &row.discovered.path,
                    Some(target_path),
                    &opts,
                )?;
                let bkp_note = out
                    .write_outcome
                    .as_ref()
                    .and_then(|w| w.backup_id.as_deref())
                    .unwrap_or("none");
                format!(
                    "Converted '{}' -> {} (backup={bkp_note}).",
                    row.discovered.native_session_id,
                    target_path.display()
                )
            }
            WorkflowKind::Sync {
                peers,
                canonical_path,
            } => {
                let report = self.engine.sync_once(
                    canonical_path.as_deref(),
                    None,
                    peers,
                    &SyncOptions::default(),
                    &CancellationToken::new(),
                )?;
                format!(
                    "Sync committed (session={}, ingested={}, projected={}).",
                    report.session_id,
                    report.ingested_entries,
                    report.projected_targets.len()
                )
            }
            WorkflowKind::Rollback { backup_id, force } => {
                let rec = self.engine.rollback_backup(backup_id, *force)?;
                format!(
                    "Rolled back backup '{}' across {} target(s).",
                    rec.backup_id,
                    rec.targets.len()
                )
            }
        };

        preview.confirmed = true;
        preview.applied_summary = Some(result_msg.clone());
        let _ = self.refresh_sessions();
        self.status_line = result_msg.clone();
        Ok(result_msg)
    }

    /// Dismisses the active [`WorkflowPreview`] modal without touching disk or databases.
    pub fn cancel_workflow(&mut self) {
        self.workflow_modal = None;
        self.status_line = "Workflow canceled cleanly (no changes written).".to_owned();
    }

    /// Processes one keyboard input event cleanly across modal, filter, and navigation states.
    pub fn handle_key(&mut self, key: KeyEvent) -> Result<(), Error> {
        if self.workflow_modal.is_some() {
            match key.code {
                KeyCode::Char('y' | 'Y') | KeyCode::Enter => {
                    let _ = self.confirm_workflow()?;
                }
                KeyCode::Esc | KeyCode::Char('n' | 'N') => {
                    self.cancel_workflow();
                }
                KeyCode::Char('q') => {
                    self.should_quit = true;
                }
                _ => {}
            }
            return Ok(());
        }

        if self.filter_editing {
            match key.code {
                KeyCode::Esc => {
                    self.filter_editing = false;
                    self.status_line = "Filter edit closed.".to_owned();
                }
                KeyCode::Enter => {
                    self.filter_editing = false;
                    self.apply_filter();
                    let _ = self.load_selected_session();
                }
                KeyCode::Backspace => {
                    self.filter_input.pop();
                    self.apply_filter();
                }
                KeyCode::Char(c)
                    if !key.modifiers.contains(KeyModifiers::CONTROL)
                        && !key.modifiers.contains(KeyModifiers::ALT) =>
                {
                    self.filter_input.push(c);
                    self.apply_filter();
                }
                _ => {}
            }
            return Ok(());
        }

        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
            }
            KeyCode::Char('1') => {
                self.active_tab = ViewTab::Browser;
            }
            KeyCode::Char('2') => {
                self.load_selected_session_if_needed()?;
                self.active_tab = ViewTab::Explorer;
            }
            KeyCode::Char('3') => {
                self.load_selected_session_if_needed()?;
                self.active_tab = ViewTab::Inspector;
            }
            KeyCode::Char('4') => {
                self.active_tab = ViewTab::Workflow;
            }
            KeyCode::Tab => {
                let next = self.active_tab.next();
                if matches!(next, ViewTab::Explorer | ViewTab::Inspector) {
                    self.load_selected_session_if_needed()?;
                }
                self.active_tab = next;
            }
            KeyCode::Char('/') => {
                self.active_tab = ViewTab::Browser;
                self.filter_editing = true;
                self.status_line =
                    "Filter mode: type text or JSON Trilean predicate `{...}`, Enter to finish."
                        .to_owned();
            }
            KeyCode::Char('r') => {
                self.refresh_sessions()?;
            }
            KeyCode::Down | KeyCode::Char('j') => match self.active_tab {
                ViewTab::Browser => {
                    if !self.filtered_indices.is_empty()
                        && self.selected_session + 1 < self.filtered_indices.len()
                    {
                        self.selected_session += 1;
                        self.load_selected_session()?;
                    }
                }
                ViewTab::Explorer | ViewTab::Inspector => {
                    let len = self.visible_entries().len();
                    if len > 0 && self.selected_entry + 1 < len {
                        self.selected_entry += 1;
                    }
                }
                ViewTab::Workflow => {}
            },
            KeyCode::Up | KeyCode::Char('k') => match self.active_tab {
                ViewTab::Browser => {
                    if self.selected_session > 0 {
                        self.selected_session -= 1;
                        self.load_selected_session()?;
                    }
                }
                ViewTab::Explorer | ViewTab::Inspector => {
                    if self.selected_entry > 0 {
                        self.selected_entry -= 1;
                    }
                }
                ViewTab::Workflow => {}
            },
            KeyCode::Enter if self.active_tab == ViewTab::Browser => {
                self.load_selected_session()?;
                self.active_tab = ViewTab::Explorer;
            }
            _ => {}
        }

        Ok(())
    }
}
