//! In-place `ExaDev/agent-shim` identity resolution (`~/.agent-shim/identities/<id>`,
//! legacy `~/.claude-use`, `CLAUDE_CONFIG_DIR`, `AGENT_SHIM_IDENTITY_ID`,
//! `CLAUDE_CODE_TASK_LIST_ID`) and loop-guarded `projects/` symlink discovery.

use crate::ports::{DiscoveredSessionFile, IdentityPort, IdentityProfile};
use agent_session_schema::{Error, ErrorKind};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Environment variable selecting an active `agent-shim` identity ID.
pub const ENV_AGENT_SHIM_IDENTITY_ID: &str = "AGENT_SHIM_IDENTITY_ID";
/// Environment variable overriding the `.agent-shim` state root directory.
pub const ENV_AGENT_SHIM_HOME: &str = "AGENT_SHIM_HOME";
/// Environment variable pinning a keychain-bound Claude Code configuration directory in place.
pub const ENV_CLAUDE_CONFIG_DIR: &str = "CLAUDE_CONFIG_DIR";
/// Environment variable isolating task list roots across identities.
pub const ENV_CLAUDE_CODE_TASK_LIST_ID: &str = "CLAUDE_CODE_TASK_LIST_ID";

/// Snapshot of relevant environment variables avoiding process-global mutation.
#[derive(Debug, Clone, Default)]
pub struct EnvSnapshot {
    vars: BTreeMap<String, String>,
}

impl EnvSnapshot {
    /// Captures the current process environment once.
    #[must_use]
    pub fn capture_os() -> Self {
        Self {
            vars: std::env::vars().collect(),
        }
    }

    /// Creates an empty [`EnvSnapshot`] for deterministic tests.
    #[must_use]
    pub fn empty() -> Self {
        Self::default()
    }

    /// Inserts an environment variable binding for deterministic simulation.
    #[must_use]
    pub fn with_var(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.vars.insert(key.into(), value.into());
        self
    }

    /// Returns the non-empty value bound to `key`, if present.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.get_non_empty(key)
    }

    fn get_non_empty(&self, key: &str) -> Option<&str> {
        self.vars
            .get(key)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }
}

/// Returns `true` if `file_name` marks a non-live Claude Code archive (`.superseded-*` or `.orphaned-*`).
#[must_use]
pub fn is_archived_session_filename(file_name: &str) -> bool {
    file_name.contains(".superseded-") || file_name.contains(".orphaned-")
}

/// OS implementation of [`IdentityPort`] guaranteeing strict in-place keychain path preservation.
#[derive(Debug, Clone)]
pub struct OsIdentityPort {
    env: EnvSnapshot,
}

impl Default for OsIdentityPort {
    fn default() -> Self {
        Self::from_os_env()
    }
}

impl OsIdentityPort {
    /// Constructs an [`OsIdentityPort`] reading a snapshot of the host OS environment.
    #[must_use]
    pub fn from_os_env() -> Self {
        Self {
            env: EnvSnapshot::capture_os(),
        }
    }

    /// Constructs an [`OsIdentityPort`] from an explicit [`EnvSnapshot`].
    #[must_use]
    pub fn from_env_snapshot(env: EnvSnapshot) -> Self {
        Self { env }
    }

    fn home_dir(&self) -> Option<PathBuf> {
        self.env
            .get_non_empty("HOME")
            .or_else(|| self.env.get_non_empty("USERPROFILE"))
            .map(PathBuf::from)
    }

    /// Resolves the `agent-shim` state root (`AGENT_SHIM_HOME` else `~/.agent-shim`,
    /// or legacy `~/.claude-use` in place if it exists and `~/.agent-shim` does not).
    #[must_use]
    pub fn resolve_state_root(&self) -> Option<(PathBuf, bool)> {
        if let Some(explicit) = self.env.get_non_empty(ENV_AGENT_SHIM_HOME) {
            let root = PathBuf::from(explicit);
            let is_legacy = root.file_name().and_then(|s| s.to_str()) == Some(".claude-use");
            return Some((root, is_legacy));
        }
        let home = self.home_dir()?;
        let modern = home.join(".agent-shim");
        if modern.exists() {
            return Some((modern, false));
        }
        let legacy = home.join(".claude-use");
        if legacy.exists() {
            return Some((legacy, true));
        }
        Some((modern, false))
    }

    fn visit_projects_dir(
        dir: &Path,
        identity_id: &str,
        include_archives: bool,
        visited_canonical: &mut BTreeSet<PathBuf>,
        #[cfg(unix)] visited_inodes: &mut BTreeSet<(u64, u64)>,
        out: &mut Vec<DiscoveredSessionFile>,
    ) -> Result<(), Error> {
        #[cfg(unix)]
        if let Ok(meta) = fs::metadata(dir) {
            use std::os::unix::fs::MetadataExt as _;
            if !visited_inodes.insert((meta.dev(), meta.ino())) {
                return Ok(());
            }
        }
        if let Ok(canon) = fs::canonicalize(dir)
            && !visited_canonical.insert(canon)
        {
            return Ok(());
        }

        let Ok(rd) = fs::read_dir(dir) else {
            return Ok(());
        };
        let mut child_paths = Vec::new();
        for entry in rd {
            let entry = entry.map_err(|err| {
                Error::new(
                    ErrorKind::IoError,
                    "IDENTITY_READ_DIR_FAILED",
                    format!("failed iterating '{}': {err}", dir.display()),
                )
            })?;
            child_paths.push(entry.path());
        }
        child_paths.sort();

        for path in child_paths {
            let Ok(meta) = fs::metadata(&path) else {
                // Skip dangling symlinks cleanly without aborting discovery.
                continue;
            };
            if meta.is_dir() {
                Self::visit_projects_dir(
                    &path,
                    identity_id,
                    include_archives,
                    visited_canonical,
                    #[cfg(unix)]
                    visited_inodes,
                    out,
                )?;
            } else if meta.is_file() {
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
                let is_archive = is_archived_session_filename(name);
                if !name.ends_with(".jsonl") && !is_archive {
                    continue;
                }
                if is_archive && !include_archives {
                    continue;
                }
                out.push(DiscoveredSessionFile {
                    harness: "claude-code".to_owned(),
                    identity_id: Some(identity_id.to_owned()),
                    path,
                    is_archive,
                });
            }
        }
        Ok(())
    }
}

impl IdentityPort for OsIdentityPort {
    fn resolve_active_identity(&self) -> Result<Option<IdentityProfile>, Error> {
        let task_list_id = self
            .env
            .get_non_empty(ENV_CLAUDE_CODE_TASK_LIST_ID)
            .map(str::to_owned);
        let explicit_dir = self
            .env
            .get_non_empty(ENV_CLAUDE_CONFIG_DIR)
            .map(PathBuf::from);
        let explicit_id = self.env.get_non_empty(ENV_AGENT_SHIM_IDENTITY_ID);

        if let Some(config_dir) = explicit_dir {
            let id = explicit_id
                .map(str::to_owned)
                .or_else(|| {
                    config_dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| "default".to_owned());
            let (root_dir, is_legacy) = self
                .resolve_state_root()
                .unwrap_or_else(|| (config_dir.clone(), false));
            return Ok(Some(IdentityProfile {
                id,
                root_dir,
                claude_config_dir: config_dir,
                claude_task_list_id: task_list_id,
                is_legacy,
            }));
        }

        let Some((state_root, is_legacy)) = self.resolve_state_root() else {
            return Ok(None);
        };

        if let Some(id) = explicit_id {
            let config_dir = state_root.join("identities").join(id);
            return Ok(Some(IdentityProfile {
                id: id.to_owned(),
                root_dir: state_root,
                claude_config_dir: config_dir,
                claude_task_list_id: task_list_id,
                is_legacy,
            }));
        }

        let active_marker = state_root.join("active-identity");
        if active_marker.is_file()
            && let Ok(raw_id) = fs::read_to_string(&active_marker)
        {
            let trimmed = raw_id.trim();
            if !trimmed.is_empty() {
                return Ok(Some(IdentityProfile {
                    id: trimmed.to_owned(),
                    root_dir: state_root.clone(),
                    claude_config_dir: state_root.join("identities").join(trimmed),
                    claude_task_list_id: task_list_id,
                    is_legacy,
                }));
            }
        }

        if let Some(home) = self.home_dir() {
            let default_claude = home.join(".claude");
            if default_claude.exists() {
                return Ok(Some(IdentityProfile {
                    id: "default".to_owned(),
                    root_dir: state_root,
                    claude_config_dir: default_claude,
                    claude_task_list_id: task_list_id,
                    is_legacy,
                }));
            }
        }

        Ok(None)
    }

    fn list_identities(&self) -> Result<Vec<IdentityProfile>, Error> {
        let mut out = Vec::new();
        let task_list_id = self
            .env
            .get_non_empty(ENV_CLAUDE_CODE_TASK_LIST_ID)
            .map(str::to_owned);

        if let Some((state_root, is_legacy)) = self.resolve_state_root() {
            let identities_dir = state_root.join("identities");
            if identities_dir.is_dir() {
                let rd = fs::read_dir(&identities_dir).map_err(|err| {
                    Error::new(
                        ErrorKind::IoError,
                        "IDENTITIES_READ_FAILED",
                        format!("failed reading '{}': {err}", identities_dir.display()),
                    )
                })?;
                let mut subdirs: Vec<PathBuf> =
                    rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
                subdirs.sort();
                for path in subdirs {
                    if !path.is_dir() {
                        continue;
                    }
                    let Some(id) = path.file_name().and_then(|n| n.to_str()) else {
                        continue;
                    };
                    out.push(IdentityProfile {
                        id: id.to_owned(),
                        root_dir: state_root.clone(),
                        claude_config_dir: path,
                        claude_task_list_id: task_list_id.clone(),
                        is_legacy,
                    });
                }
            }
        }

        // Also surface legacy ~/.claude-use in place when state_root is ~/.agent-shim without merging roots.
        if let Some(home) = self.home_dir() {
            let legacy_root = home.join(".claude-use");
            if legacy_root.is_dir() && !out.iter().any(|p| p.root_dir == legacy_root) {
                let legacy_identities = legacy_root.join("identities");
                if legacy_identities.is_dir()
                    && let Ok(rd) = fs::read_dir(&legacy_identities)
                {
                    let mut subdirs: Vec<PathBuf> =
                        rd.filter_map(|e| e.ok().map(|x| x.path())).collect();
                    subdirs.sort();
                    for path in subdirs {
                        if path.is_dir()
                            && let Some(id) = path.file_name().and_then(|n| n.to_str())
                        {
                            out.push(IdentityProfile {
                                id: id.to_owned(),
                                root_dir: legacy_root.clone(),
                                claude_config_dir: path,
                                claude_task_list_id: task_list_id.clone(),
                                is_legacy: true,
                            });
                        }
                    }
                }
            }
        }

        Ok(out)
    }

    fn discover_claude_projects(
        &self,
        profile: &IdentityProfile,
        include_archives: bool,
    ) -> Result<Vec<DiscoveredSessionFile>, Error> {
        let projects_dir = profile.claude_config_dir.join("projects");
        if !projects_dir.exists() {
            return Ok(Vec::new());
        }
        let mut out = Vec::new();
        let mut visited_canonical = BTreeSet::new();
        #[cfg(unix)]
        let mut visited_inodes = BTreeSet::new();

        Self::visit_projects_dir(
            &projects_dir,
            &profile.id,
            include_archives,
            &mut visited_canonical,
            #[cfg(unix)]
            &mut visited_inodes,
            &mut out,
        )?;
        Ok(out)
    }
}
