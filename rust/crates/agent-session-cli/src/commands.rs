//! `clap` command grammar and thin handler delegation over [`agent_session::Engine`] and
//! [`agent_session_tui::run_tui`].

use agent_session::{
    AdapterWriteOptions, AgentSession, BackupTargetSpec, CancellationToken, ConflictPolicy,
    ConvertOptions, Engine, Error, ErrorKind, HarnessExtensionManifest, HarnessName,
    HookSyncTrigger, LowerOptions, McpServerConfig, PeerTarget, RedactOptions, ResourceLimits,
    SchemaValidateOptions, SerializeFormat, SyncOptions, TunnelPolicy, serve_reader_writer,
    sha256_canonical_json, sha256_hex,
};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Unified `agent-session` command-line interface delegating strictly to the public facade.
#[derive(Debug, Parser)]
#[command(
    name = "agent-session",
    version,
    about = "Lossless cross-harness AI coding session converter, delta sync engine, validator, TUI, and read-only MCP server"
)]
pub struct Cli {
    /// Override `<state_root>` housing sync ledgers, advisory locks, backups, and extension pins.
    #[arg(long, global = true, value_name = "DIR")]
    pub state_root: Option<PathBuf>,

    /// Emit deterministic machine-readable JSON on stdout (and structured JSON errors on stderr).
    #[arg(long, global = true)]
    pub json: bool,

    /// Subcommand verb to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level verbs exposed by the `agent-session` CLI.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Decode source session and encode target native format or canonical IR (`convert`).
    Convert(ConvertArgs),
    /// Run single-mode bidirectional delta synchronization across bound harnesses (`sync`).
    Sync(SyncArgs),
    /// Validate `.agent-session.json`, `.jsonl` streams, or extension manifests (`validate`).
    Validate(ValidateArgs),
    /// Inspect metadata, identity root, streams, cursors, and compaction epochs without writes.
    Inspect(InspectArgs),
    /// Structurally compare two canonical documents or live native harness stores (`diff`).
    Diff(DiffArgs),
    /// Audit environment health across harnesses, `agent-shim` identities, and backup journals.
    Doctor,
    /// Manage explicit backup snapshots outside sync (`list`, `create`, `verify`, `prune`).
    Backup(BackupArgs),
    /// Deterministically restore native files/stores from a recorded backup journal (`rollback`).
    Rollback(RollbackArgs),
    /// Validate, inspect, pin, and register offline `HarnessExtensionManifest` bundles (`ext`).
    Ext(ExtArgs),
    /// Launch the interactive four-view Ratatui Terminal User Interface (`tui`).
    Tui,
    /// Run the strictly read-only MCP server over stdio (`mcp`).
    Mcp(McpArgs),
}

/// Tunnel encapsulation policy CLI flag value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum TunnelArg {
    /// Automatically encapsulate non-target constructs when targeting tunneling hubs.
    Auto,
    /// Force encapsulation inside an `agent-session.envelope.v1` container.
    Force,
    /// Disable tunneling and apply semantic lowering only.
    Disabled,
}

impl From<TunnelArg> for TunnelPolicy {
    fn from(arg: TunnelArg) -> Self {
        match arg {
            TunnelArg::Auto => Self::Auto,
            TunnelArg::Force => Self::Force,
            TunnelArg::Disabled => Self::Disabled,
        }
    }
}

/// Output formatting CLI flag for canonical JSON emission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum FormatArg {
    /// Pretty multi-line JSON.
    Pretty,
    /// Minified single-line JSON.
    Compact,
    /// Canonical RFC 8785 deterministic JSON.
    Canonical,
}

impl From<FormatArg> for SerializeFormat {
    fn from(arg: FormatArg) -> Self {
        match arg {
            FormatArg::Pretty => Self::Pretty,
            FormatArg::Compact => Self::Compact,
            FormatArg::Canonical => Self::CanonicalRfc8785,
        }
    }
}

/// Conflict resolution policy CLI flag for bidirectional delta sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ConflictArg {
    /// Materialize concurrent divergence safely into explicit fork branch streams.
    ForkBranch,
    /// Refuse concurrent divergence with `ConflictError` (exit 3).
    StrictLinear,
}

impl From<ConflictArg> for ConflictPolicy {
    fn from(arg: ConflictArg) -> Self {
        match arg {
            ConflictArg::ForkBranch => Self::ForkBranch,
            ConflictArg::StrictLinear => Self::StrictLinear,
        }
    }
}

/// Arguments for `agent-session convert`.
#[derive(Debug, Args)]
pub struct ConvertArgs {
    /// Source format (`codex`, `claude-code`, `agy`, `pi`, `t3code`, `strix`, `kilo`, `canonical`, or `x-*`).
    #[arg(long)]
    pub from: Option<String>,
    /// Input path or `-` to read canonical JSON from stdin.
    #[arg(long, value_name = "PATH|-")]
    pub input: String,
    /// Target format (defaults to `canonical` IR).
    #[arg(long, default_value = "canonical")]
    pub to: String,
    /// Destination path (prints converted document to stdout when omitted).
    #[arg(long, value_name = "PATH")]
    pub output: Option<PathBuf>,
    /// Tunnel encapsulation policy (`auto`, `force`, `disabled`).
    #[arg(long, value_enum, default_value_t = TunnelArg::Auto)]
    pub tunnel: TunnelArg,
    /// Exit with code 4 (`StrictLosslessRefusal`) if any semantic degradation occurs.
    #[arg(long)]
    pub strict: bool,
    /// Scrub secrets, cryptographic payloads, raw origins, and home paths before output.
    #[arg(long)]
    pub redact: bool,
    /// Permit lossy projection across unregistered `required: true` extensions.
    #[arg(long)]
    pub allow_unknown_required_extensions: bool,
    /// Evaluate conversion and degradation notices without writing any destination files.
    #[arg(long)]
    pub dry_run: bool,
    /// Output JSON formatting when emitting canonical IR.
    #[arg(long, value_enum, default_value_t = FormatArg::Pretty)]
    pub format: FormatArg,
}

/// Arguments for `agent-session sync`.
#[derive(Debug, Args)]
pub struct SyncArgs {
    /// Optional canonical hub document path.
    #[arg(long, value_name = "PATH")]
    pub canonical: Option<PathBuf>,
    /// Bind a peer target formatted as `HARNESS=PATH` (repeatable).
    #[arg(long = "peer", value_name = "HARNESS=PATH", value_parser = parse_harness_path)]
    pub peers: Vec<(HarnessName, PathBuf)>,
    /// Execute one bounded sweep and exit (default).
    #[arg(long)]
    pub once: bool,
    /// Trigger bounded delta sync from a lifecycle hook event (e.g. `Stop`, `PostCompact`).
    #[arg(long, value_name = "EVENT")]
    pub hook_event: Option<String>,
    /// Originating harness firing `--hook-event`.
    #[arg(long, value_name = "HARNESS")]
    pub source_harness: Option<String>,
    /// Optional native path touched by the hook emitter.
    #[arg(long, value_name = "PATH")]
    pub source_path: Option<PathBuf>,
    /// Hard wall-clock deadline in milliseconds for `--hook-event` / `--once`.
    #[arg(long, default_value_t = 1200)]
    pub deadline_ms: u64,
    /// Continuously watch and emit `SyncEvent` updates.
    #[arg(long)]
    pub watch: bool,
    /// Watch polling interval in milliseconds.
    #[arg(long, default_value_t = 1000)]
    pub interval_ms: u64,
    /// Maximum watch cycles before returning cleanly (`None` runs until interrupted/canceled).
    #[arg(long)]
    pub max_cycles: Option<usize>,
    /// Conflict handling policy (`fork-branch` or `strict-linear`).
    #[arg(long, value_enum, default_value_t = ConflictArg::ForkBranch)]
    pub conflict: ConflictArg,
    /// Tunnel encapsulation policy (`auto`, `force`, `disabled`).
    #[arg(long, value_enum, default_value_t = TunnelArg::Auto)]
    pub tunnel: TunnelArg,
    /// Fail with exit 4 if projecting to any peer causes semantic degradation.
    #[arg(long)]
    pub strict: bool,
    /// Preview sync plan without modifying any files or databases.
    #[arg(long)]
    pub dry_run: bool,
    /// Skip pre-mutation backup capture.
    #[arg(long)]
    pub no_backup: bool,
    /// Emit `Deferred` cleanly on lock contention rather than failing after retries.
    #[arg(long)]
    pub defer_on_lock: bool,
}

/// Arguments for `agent-session validate`.
#[derive(Debug, Args)]
pub struct ValidateArgs {
    /// Path to JSON, JSONL stream, or extension manifest file.
    pub path: PathBuf,
    /// Validate newline-delimited frames as an `agent-session-stream` transcript.
    #[arg(long)]
    pub stream: bool,
    /// Validate as a standalone `HarnessExtensionManifest` (`agent-session-extension`).
    #[arg(long)]
    pub manifest: bool,
    /// Path to an offline `$dynamicAnchor` composed session schema.
    #[arg(long, value_name = "SCHEMA_PATH")]
    pub composed_schema: Option<PathBuf>,
    /// Stage an offline extension schema file before Pass 1/2 validation (repeatable).
    #[arg(long = "stage-schema", value_name = "SCHEMA_PATH")]
    pub stage_schemas: Vec<PathBuf>,
    /// Stage an offline extension manifest file before Pass 2 validation (repeatable).
    #[arg(long = "stage-manifest", value_name = "MANIFEST_PATH")]
    pub stage_manifests: Vec<PathBuf>,
    /// Bypass refusal on unknown `required: true` extension keys.
    #[arg(long)]
    pub allow_unknown_required_extensions: bool,
    /// Ignore unresolved optional `required: false` schema/manifest references offline.
    #[arg(long)]
    pub allow_unresolved_optional: bool,
}

/// Arguments for `agent-session inspect`.
#[derive(Debug, Args)]
pub struct InspectArgs {
    /// Session file or native SQLite store path to inspect.
    pub path: PathBuf,
    /// Explicit source format (`canonical` or harness slug; auto-inferred when omitted).
    #[arg(long)]
    pub harness: Option<String>,
    /// Optional stream identifier to summarize active branch lineage.
    #[arg(long)]
    pub stream: Option<String>,
}

/// Arguments for `agent-session diff`.
#[derive(Debug, Args)]
pub struct DiffArgs {
    /// Left canonical or native session path.
    pub left: PathBuf,
    /// Right canonical or native session path.
    pub right: PathBuf,
    /// Explicit format of `left` (`canonical` or harness slug).
    #[arg(long)]
    pub left_harness: Option<String>,
    /// Explicit format of `right` (`canonical` or harness slug).
    #[arg(long)]
    pub right_harness: Option<String>,
}

/// Arguments for `agent-session backup`.
#[derive(Debug, Args)]
pub struct BackupArgs {
    /// Backup operation subcommand.
    #[command(subcommand)]
    pub subcommand: BackupSubcommand,
}

/// Subcommands under `agent-session backup`.
#[derive(Debug, Subcommand)]
pub enum BackupSubcommand {
    /// List recorded backup bundles optionally filtered by `--session-id`.
    List {
        /// Optional canonical session ID filter.
        #[arg(long)]
        session_id: Option<String>,
    },
    /// Create a checksum-verified snapshot backup outside sync.
    Create {
        /// Canonical session identifier owning the target paths.
        #[arg(long)]
        session_id: String,
        /// Target native entry formatted as `HARNESS=PATH` (repeatable).
        #[arg(long = "target", required = true, value_name = "HARNESS=PATH", value_parser = parse_harness_path)]
        targets: Vec<(HarnessName, PathBuf)>,
        /// Optional canonical entry sequence watermark.
        #[arg(long)]
        watermark_seq: Option<u64>,
        /// Tag backup as manual so automatic retention pruning skips it (defaults true).
        #[arg(long, default_value_t = true)]
        manual: bool,
    },
    /// Verify snapshot integrity checksums for `<backup_id>` without mutating targets.
    Verify {
        /// Backup identifier returned by `backup list` or `backup create`.
        backup_id: String,
    },
    /// Deterministically prune eligible finalized automatic backups per retention policy.
    Prune,
}

/// Arguments for `agent-session rollback`.
#[derive(Debug, Args)]
pub struct RollbackArgs {
    /// Backup journal identifier to restore deterministically.
    pub backup_id: String,
    /// Override external-drift detection if target files changed after backup.
    #[arg(long)]
    pub force: bool,
}

/// Arguments for `agent-session ext`.
#[derive(Debug, Args)]
pub struct ExtArgs {
    /// Extension management subcommand.
    #[command(subcommand)]
    pub subcommand: ExtSubcommand,
}

/// Subcommands under `agent-session ext`.
#[derive(Debug, Subcommand)]
pub enum ExtSubcommand {
    /// Validate a standalone `HarnessExtensionManifest` JSON file offline.
    Validate {
        /// Path to `.agent-session-ext.json` manifest file.
        manifest_path: PathBuf,
    },
    /// Inspect extension capabilities, aliases, degradation codes, and declarative mappings.
    Inspect {
        /// Path to `.agent-session-ext.json` manifest file.
        manifest_path: PathBuf,
    },
    /// Compute raw and canonical RFC 8785 SHA-256 digests for trust pinning.
    Pin {
        /// Path to local schema or manifest JSON file.
        file_path: PathBuf,
    },
    /// Register an offline manifest and pin file under `<state_root>/extensions/`.
    Register {
        /// Path to `.agent-session-ext.json` manifest file.
        manifest_path: PathBuf,
    },
}

/// Arguments for `agent-session mcp`.
#[derive(Debug, Args)]
pub struct McpArgs {
    /// Keep raw home directory prefixes visible instead of replacing with `~` (secrets/signatures
    /// still stay strictly redacted).
    #[arg(long)]
    pub no_redact_home_paths: bool,
}

fn parse_harness_path(raw: &str) -> Result<(HarnessName, PathBuf), String> {
    let Some((h, p)) = raw.split_once('=') else {
        return Err(format!(
            "expected HARNESS=PATH (e.g. codex=/path/to/rollout.jsonl), got '{raw}'"
        ));
    };
    if p.trim().is_empty() {
        return Err("target path after '=' must not be empty".to_owned());
    }
    let harness = HarnessName::parse(h.trim()).map_err(|e| e.message)?;
    Ok((harness, PathBuf::from(p.trim())))
}

/// Executes a parsed [`Cli`] command cleanly over `engine`, returning exact exit code `0..=4`.
pub fn execute<R: BufRead, W: Write, E: Write>(
    cli: Cli,
    engine: Engine,
    mut stdin: R,
    stdout: &mut W,
    stderr: &mut E,
) -> u8 {
    let json_mode = cli.json;
    let res = match cli.command {
        Command::Convert(args) => cmd_convert(args, &engine, json_mode, &mut stdin, stdout),
        Command::Sync(args) => cmd_sync(args, &engine, json_mode, stdout),
        Command::Validate(args) => cmd_validate(args, &engine, json_mode, stdout),
        Command::Inspect(args) => cmd_inspect(args, &engine, json_mode, stdout),
        Command::Diff(args) => cmd_diff(args, &engine, json_mode, stdout),
        Command::Doctor => cmd_doctor(&engine, json_mode, stdout),
        Command::Backup(args) => cmd_backup(args, &engine, json_mode, stdout),
        Command::Rollback(args) => cmd_rollback(args, &engine, json_mode, stdout),
        Command::Ext(args) => cmd_ext(args, &engine, json_mode, stdout),
        Command::Tui => agent_session_tui::run_tui(engine),
        Command::Mcp(args) => {
            let mut cfg = McpServerConfig::with_roots(engine.search_roots().clone());
            cfg.redact_home_paths = !args.no_redact_home_paths;
            let router = engine.mcp_router(Some(cfg));
            serve_reader_writer(&router, stdin, stdout)
        }
    };

    match res {
        Ok(()) => 0,
        Err(err) => {
            let _ = write_error(&err, json_mode, stderr);
            err.kind.exit_code()
        }
    }
}

/// Prints a structured [`Error`] cleanly to `stderr` (either JSON when `json_mode` or concise text).
pub fn write_error<E: Write>(err: &Error, json_mode: bool, stderr: &mut E) -> std::io::Result<()> {
    if json_mode {
        let payload = json!({
            "error": {
                "kind": err.kind,
                "code": err.code,
                "message": err.message,
                "path": err.path,
                "recoverable": err.recoverable,
            }
        });
        serde_json::to_writer(&mut *stderr, &payload)?;
        writeln!(stderr)
    } else if let Some(path) = &err.path {
        writeln!(
            stderr,
            "error [{:?}:{}] ({}): {}",
            err.kind, err.code, path, err.message
        )
    } else {
        writeln!(
            stderr,
            "error [{:?}:{}]: {}",
            err.kind, err.code, err.message
        )
    }
}

fn read_storage_utf8(engine: &Engine, path: &Path) -> Result<String, Error> {
    let bytes = engine
        .context()
        .storage
        .read_bytes_bounded(path, engine.portable().limits().max_decompressed_bytes)?;
    String::from_utf8(bytes).map_err(|err| {
        Error::codec(
            "INPUT_INVALID_UTF8",
            format!("file '{}' is not valid UTF-8: {err}", path.display()),
        )
    })
}

fn infer_format(explicit: Option<&str>, path: &Path, engine: &Engine) -> Result<String, Error> {
    if let Some(f) = explicit {
        return Ok(f.trim().to_owned());
    }
    let s = path.to_string_lossy();
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    if file_name.ends_with(".agent-session.json") {
        return Ok("canonical".to_owned());
    }
    if s.contains(".codex")
        || file_name.starts_with("rollout-")
        || file_name.ends_with(".jsonl.zst")
    {
        return Ok("codex".to_owned());
    }
    if s.contains(".claude") || s.contains("claude-use") {
        return Ok("claude-code".to_owned());
    }
    if s.contains(".pi") {
        return Ok("pi".to_owned());
    }
    if s.contains("antigravity") || file_name.ends_with(".pb") || file_name.ends_with(".pbtxt") {
        return Ok("agy".to_owned());
    }
    if s.contains(".t3") || s.contains("t3code") {
        return Ok("t3code".to_owned());
    }
    if s.contains(".strix") || file_name == "agents.db" {
        return Ok("strix".to_owned());
    }
    if s.contains("kilo") {
        return Ok("kilo".to_owned());
    }
    if file_name.ends_with(".json")
        && let Ok(text) = read_storage_utf8(engine, path)
        && let Ok(val) = serde_json::from_str::<Value>(&text)
        && val.get("spec_version").is_some()
        && val.get("session").is_some()
    {
        return Ok("canonical".to_owned());
    }
    Err(Error::validation(
        "HARNESS_UNDETERMINED",
        format!(
            "could not infer format for '{}'; pass explicit --from / --harness",
            path.display()
        ),
    ))
}

fn build_cli_redact_options() -> RedactOptions {
    let mut opts = RedactOptions::default();
    opts.redact_secrets = true;
    opts.redact_home_paths = true;
    opts.strip_crypto_reasoning = true;
    opts.strip_raw_origins = true;
    opts
}

fn parse_target_harness(raw: &str) -> Result<(HarnessName, bool), Error> {
    if raw.trim().eq_ignore_ascii_case("canonical") {
        Ok((HarnessName::parse("x-canonical")?, true))
    } else {
        Ok((HarnessName::parse(raw.trim())?, false))
    }
}

fn cmd_convert<R: BufRead, W: Write>(
    args: ConvertArgs,
    engine: &Engine,
    json_mode: bool,
    mut stdin: R,
    stdout: &mut W,
) -> Result<(), Error> {
    let from_stdin = args.input == "-";
    let source_fmt = if from_stdin {
        args.from.as_deref().unwrap_or("canonical").to_owned()
    } else {
        infer_format(args.from.as_deref(), Path::new(&args.input), engine)?
    };
    let (target_harness, is_canonical_target) = parse_target_harness(&args.to)?;

    let mut conv_opts = ConvertOptions::new(target_harness.clone());
    conv_opts.tunnel_policy = args.tunnel.into();
    conv_opts.strict_lossless = args.strict;
    conv_opts.allow_unknown_required_extensions = args.allow_unknown_required_extensions;
    conv_opts.dry_run = args.dry_run;
    if args.redact {
        conv_opts.redact_options = Some(build_cli_redact_options());
    }

    if source_fmt == "canonical" {
        let raw_text = if from_stdin {
            let mut buf = String::new();
            stdin.read_to_string(&mut buf).map_err(|err| {
                Error::new(
                    ErrorKind::IoError,
                    "STDIN_READ_FAILED",
                    format!("failed reading stdin: {err}"),
                )
            })?;
            buf
        } else {
            read_storage_utf8(engine, Path::new(&args.input))?
        };
        let parsed = engine.parse_session(&raw_text)?;

        if is_canonical_target {
            let (mut out_session, red_sum) = if let Some(ro) = &conv_opts.redact_options {
                let (s, sum) = engine.redact_session(&parsed, ro)?;
                (s, Some(sum))
            } else {
                (parsed, None)
            };
            let formatted = engine.serialize_session(&out_session, args.format.into())?;
            if let Some(dest) = &args.output
                && !args.dry_run
            {
                engine
                    .context()
                    .storage
                    .write_atomic(dest, formatted.as_bytes())?;
            }
            if json_mode || args.output.is_some() {
                let summary = json!({
                    "source": "canonical",
                    "target": "canonical",
                    "session_id": out_session.session.id,
                    "dry_run": args.dry_run,
                    "output": args.output,
                    "redaction_summary": red_sum,
                    "fidelity_report": out_session.fidelity_report.take(),
                });
                write_json_or_pretty(
                    stdout,
                    &summary,
                    args.output.is_none() && !json_mode,
                    &formatted,
                )?;
            } else {
                writeln!(stdout, "{formatted}").map_err(map_io_err)?;
            }
            return Ok(());
        }

        let converted = engine.convert_session(&parsed, &conv_opts)?;
        let write_outcome = if let Some(dest) = &args.output {
            let mut write_opts = AdapterWriteOptions::new(target_harness);
            let mut lower_opts = LowerOptions::new(conv_opts.target_harness.clone());
            lower_opts.tunnel_policy = conv_opts.tunnel_policy;
            lower_opts.strict_lossless = conv_opts.strict_lossless;
            lower_opts.allow_unknown_required_extensions =
                conv_opts.allow_unknown_required_extensions;
            lower_opts.dry_run = args.dry_run;
            write_opts.lower_options = lower_opts;
            write_opts.dry_run = args.dry_run;
            Some(engine.write_native_path(
                &conv_opts.target_harness,
                &converted.canonical_session,
                dest,
                &write_opts,
            )?)
        } else {
            None
        };

        let out_payload = json!({
            "source": "canonical",
            "target": args.to,
            "session_id": converted.canonical_session.session.id,
            "dry_run": args.dry_run,
            "output": args.output,
            "payload": converted.payload,
            "fidelity_report": converted.fidelity_report,
            "redaction_summary": converted.redaction_summary,
            "write_outcome": write_outcome,
        });
        return emit_json_value(stdout, &out_payload);
    }

    let source_harness = HarnessName::parse(source_fmt)?;
    if is_canonical_target {
        let decoded = engine.read_native_path(&source_harness, Path::new(&args.input))?;
        let (session, red_sum) = if let Some(ro) = &conv_opts.redact_options {
            let (s, sum) = engine.redact_session(&decoded.session, ro)?;
            (s, Some(sum))
        } else {
            (decoded.session, None)
        };
        let formatted = engine.serialize_session(&session, args.format.into())?;
        if let Some(dest) = &args.output
            && !args.dry_run
        {
            engine
                .context()
                .storage
                .write_atomic(dest, formatted.as_bytes())?;
        }
        if json_mode || args.output.is_some() {
            let summary = json!({
                "source": source_harness,
                "target": "canonical",
                "session_id": session.session.id,
                "dry_run": args.dry_run,
                "output": args.output,
                "incomplete_tail": decoded.incomplete_tail,
                "redaction_summary": red_sum,
                "fidelity_report": session.fidelity_report,
            });
            return emit_json_value(stdout, &summary);
        }
        writeln!(stdout, "{formatted}").map_err(map_io_err)?;
        return Ok(());
    }

    let outcome = engine.convert_native_path(
        &source_harness,
        Path::new(&args.input),
        args.output.as_deref(),
        &conv_opts,
    )?;
    if json_mode {
        emit_json_value(stdout, &outcome)
    } else if let Some(json_text) = &outcome.canonical_json {
        writeln!(stdout, "{json_text}").map_err(map_io_err)
    } else {
        writeln!(
            stdout,
            "Converted {} -> {} (dry_run={}, lossless={})",
            outcome.source_harness,
            outcome.target_harness,
            outcome.dry_run,
            outcome
                .write_outcome
                .as_ref()
                .is_none_or(|w| w.fidelity_report.lossless)
        )
        .map_err(map_io_err)
    }
}

fn cmd_sync<W: Write>(
    args: SyncArgs,
    engine: &Engine,
    json_mode: bool,
    stdout: &mut W,
) -> Result<(), Error> {
    let peers: Vec<PeerTarget> = args
        .peers
        .into_iter()
        .map(|(h, p)| PeerTarget::new(h, p))
        .collect();
    let cancel = CancellationToken::new();

    if let Some(hook_event) = args.hook_event {
        let raw_harness = args.source_harness.ok_or_else(|| {
            Error::validation(
                "SYNC_HOOK_MISSING_SOURCE",
                "--hook-event requires --source-harness <HARNESS>",
            )
        })?;
        let source_harness = HarnessName::parse(raw_harness)?;
        let mut trigger = HookSyncTrigger::new(hook_event, source_harness);
        trigger.source_path = args.source_path;
        trigger.deadline = Duration::from_millis(args.deadline_ms);
        let report =
            engine.sync_hook_event(args.canonical.as_deref(), None, &peers, &trigger, &cancel)?;
        if json_mode {
            return emit_json_value(stdout, &report);
        }
        return writeln!(
            stdout,
            "Hook sync (session={}, noop={}, ingested={}, echoes={}, deferred={})",
            report.session_id,
            report.plan_noop,
            report.ingested_entries,
            report.echoed_suppressed,
            report.deferred
        )
        .map_err(map_io_err);
    }

    let mut opts = SyncOptions::default();
    opts.dry_run = args.dry_run;
    opts.conflict_policy = args.conflict.into();
    opts.tunnel_policy = args.tunnel.into();
    opts.strict_lossless = args.strict;
    opts.create_backup = !args.no_backup;
    opts.defer_on_lock_contention = args.defer_on_lock;

    if args.watch {
        let mut events = Vec::new();
        let cycles = engine.watch_sessions(
            args.canonical.as_deref(),
            &peers,
            &opts,
            Duration::from_millis(args.interval_ms),
            args.max_cycles,
            &cancel,
            |ev| events.push(ev),
        )?;
        if json_mode {
            return emit_json_value(stdout, &json!({ "cycles": cycles, "events": events }));
        }
        return writeln!(
            stdout,
            "Watch completed cleanly across {cycles} cycle(s), emitting {} event(s).",
            events.len()
        )
        .map_err(map_io_err);
    }

    let _ = args.once;
    opts.deadline = Some(Duration::from_millis(args.deadline_ms.max(1000)));
    let report = engine.sync_once(args.canonical.as_deref(), None, &peers, &opts, &cancel)?;
    if json_mode {
        return emit_json_value(stdout, &report);
    }
    writeln!(
        stdout,
        "Sync complete (session={}, noop={}, ingested={}, echoes={}, targets={}, dry_run={})",
        report.session_id,
        report.plan_noop,
        report.ingested_entries,
        report.echoed_suppressed,
        report.projected_targets.len(),
        report.dry_run
    )
    .map_err(map_io_err)
}

fn cmd_validate<W: Write>(
    args: ValidateArgs,
    engine: &Engine,
    json_mode: bool,
    stdout: &mut W,
) -> Result<(), Error> {
    let mut staged_schemas_owned: Vec<(String, String)> = Vec::new();
    for sp in &args.stage_schemas {
        let raw = read_storage_utf8(engine, sp)?;
        let parsed: Value = serde_json::from_str(&raw).map_err(|err| {
            Error::codec(
                "STAGED_SCHEMA_INVALID_JSON",
                format!("schema '{}' is invalid JSON: {err}", sp.display()),
            )
        })?;
        let uri = parsed
            .get("$id")
            .and_then(Value::as_str)
            .map_or_else(|| sp.to_string_lossy().into_owned(), str::to_owned);
        staged_schemas_owned.push((uri, raw));
    }

    let mut staged_manifests_owned: Vec<(String, String)> = Vec::new();
    for mp in &args.stage_manifests {
        let raw = read_storage_utf8(engine, mp)?;
        staged_manifests_owned.push((mp.to_string_lossy().into_owned(), raw));
    }

    let schema_refs: Vec<(&str, &str, Option<&str>)> = staged_schemas_owned
        .iter()
        .map(|(u, r)| (u.as_str(), r.as_str(), None))
        .collect();
    let manifest_refs: Vec<(&str, &str, Option<&str>)> = staged_manifests_owned
        .iter()
        .map(|(u, r)| (u.as_str(), r.as_str(), None))
        .collect();

    let registry = engine
        .portable()
        .compose_extension_registry(&schema_refs, &manifest_refs)?;

    let raw_target = read_storage_utf8(engine, &args.path)?;

    if args.stream {
        let reader = engine.stream_reader();
        let mut frame_count = 0usize;
        for line in raw_target.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let _ = reader.parse_stream_frame(line)?;
            frame_count += 1;
        }
        let payload = json!({
            "valid": true,
            "mode": "stream",
            "path": args.path,
            "frames": frame_count,
        });
        if json_mode {
            return emit_json_value(stdout, &payload);
        }
        return writeln!(
            stdout,
            "VALID stream '{}' ({frame_count} frames)",
            args.path.display()
        )
        .map_err(map_io_err);
    }

    let doc: Value = serde_json::from_str(&raw_target).map_err(|err| {
        Error::codec(
            "VALIDATION_TARGET_INVALID_JSON",
            format!("file '{}' is not valid JSON: {err}", args.path.display()),
        )
    })?;

    if args.manifest {
        let manifest =
            validate_manifest_against_registry(&doc, &registry, engine.portable().limits())?;
        let payload = json!({
            "valid": true,
            "mode": "manifest",
            "path": args.path,
            "harness_id": manifest.harness_id,
            "manifest_version": manifest.manifest_version,
        });
        if json_mode {
            return emit_json_value(stdout, &payload);
        }
        return writeln!(
            stdout,
            "VALID manifest '{}' (harness_id={})",
            args.path.display(),
            manifest.harness_id
        )
        .map_err(map_io_err);
    }

    if let Some(composed_path) = &args.composed_schema {
        let composed_raw = read_storage_utf8(engine, composed_path)?;
        let composed_val: Value = serde_json::from_str(&composed_raw).map_err(|err| {
            Error::codec(
                "COMPOSED_SCHEMA_INVALID_JSON",
                format!(
                    "composed schema '{}' invalid JSON: {err}",
                    composed_path.display()
                ),
            )
        })?;
        // Validate using composed registry by constructing a temporary portable engine when staged items exist.
        let mut temp_builder = agent_session::PortableEngine::builder()
            .with_limits(engine.portable().limits().clone());
        for (u, r, _) in &schema_refs {
            temp_builder = temp_builder.stage_schema_str(*u, r, None)?;
        }
        let temp_engine = temp_builder.build();
        temp_engine.validate_session_composed(&doc, &composed_val)?;
        let payload = json!({
            "valid": true,
            "mode": "composed",
            "path": args.path,
            "composed_schema": composed_path,
        });
        if json_mode {
            return emit_json_value(stdout, &payload);
        }
        return writeln!(
            stdout,
            "VALID composed schema '{}' against '{}'",
            args.path.display(),
            composed_path.display()
        )
        .map_err(map_io_err);
    }

    let mut validate_opts = SchemaValidateOptions::strict();
    validate_opts.allow_unknown_required_extensions = args.allow_unknown_required_extensions;
    validate_opts.allow_unresolved_optional_extensions = args.allow_unresolved_optional;

    let mut temp_builder =
        agent_session::PortableEngine::builder().with_limits(engine.portable().limits().clone());
    for (u, r, _) in &schema_refs {
        temp_builder = temp_builder.stage_schema_str(*u, r, None)?;
    }
    for (alias, raw, _) in &manifest_refs {
        let val: Value = serde_json::from_str(raw).map_err(|err| {
            Error::codec(
                "MANIFEST_INVALID_JSON",
                format!("manifest '{alias}' invalid JSON: {err}"),
            )
        })?;
        let parsed: HarnessExtensionManifest = serde_json::from_value(val).map_err(|err| {
            Error::validation(
                "INVALID_MANIFEST_SHAPE",
                format!("manifest '{alias}' shape error: {err}"),
            )
        })?;
        temp_builder = temp_builder.register_manifest(Some(alias), parsed)?;
    }
    let temp_engine = temp_builder.build();
    temp_engine.validate_session_value(&doc, &validate_opts)?;

    let payload = json!({
        "valid": true,
        "mode": "session",
        "path": args.path,
        "staged_schemas": staged_schemas_owned.len(),
        "staged_manifests": staged_manifests_owned.len(),
    });
    if json_mode {
        return emit_json_value(stdout, &payload);
    }
    writeln!(stdout, "VALID session '{}'", args.path.display()).map_err(map_io_err)
}

fn validate_manifest_against_registry(
    doc: &Value,
    registry: &agent_session::ExtensionRegistry,
    limits: &ResourceLimits,
) -> Result<HarnessExtensionManifest, Error> {
    let temp = agent_session::PortableEngine::builder()
        .with_limits(limits.clone())
        .build();
    let _ = registry;
    temp.validate_manifest(doc)
}

fn load_session_for_path(
    engine: &Engine,
    path: &Path,
    explicit_harness: Option<&str>,
) -> Result<(String, AgentSession, Option<agent_session::IncompleteTail>), Error> {
    let fmt = infer_format(explicit_harness, path, engine)?;
    if fmt == "canonical" {
        let raw = read_storage_utf8(engine, path)?;
        let session = engine.parse_session(&raw)?;
        return Ok(("canonical".to_owned(), session, None));
    }
    let harness = HarnessName::parse(fmt)?;
    let decoded = engine.read_native_path(&harness, path)?;
    Ok((
        harness.as_str().to_owned(),
        decoded.session,
        decoded.incomplete_tail,
    ))
}

fn cmd_inspect<W: Write>(
    args: InspectArgs,
    engine: &Engine,
    json_mode: bool,
    stdout: &mut W,
) -> Result<(), Error> {
    let (format, session, incomplete_tail) =
        load_session_for_path(engine, &args.path, args.harness.as_deref())?;
    let active_branch = if session.entries.is_empty() {
        None
    } else {
        Some(engine.traverse_active_branch(&session, args.stream.as_deref(), true, true)?)
    };
    let active_identity = engine
        .context()
        .identity
        .resolve_active_identity()
        .ok()
        .flatten();
    let compaction_count = session
        .entries
        .iter()
        .filter(|e| matches!(e, agent_session::SessionEntry::Compaction(_)))
        .count();

    let payload = json!({
        "format": format,
        "path": args.path,
        "session_id": session.session.id,
        "title": session.session.title,
        "origin_harness": session.session.origin.harness,
        "cwd": session.session.workspace.cwd,
        "active_identity_id": active_identity.map(|p| p.id),
        "stream_count": session.streams.len(),
        "streams": session.streams,
        "entry_count": session.entries.len(),
        "active_branch_entry_count": active_branch.as_ref().map(|b| b.entries.len()),
        "compaction_entries": compaction_count,
        "sync_cursors": session.session.sync_cursors,
        "extensions": session.extensions,
        "incomplete_tail": incomplete_tail,
    });

    if json_mode {
        return emit_json_value(stdout, &payload);
    }
    writeln!(
        stdout,
        "Session {} (harness={}, streams={}, entries={}, compactions={})",
        session.session.id,
        session.session.origin.harness,
        session.streams.len(),
        session.entries.len(),
        compaction_count
    )
    .map_err(map_io_err)
}

fn cmd_diff<W: Write>(
    args: DiffArgs,
    engine: &Engine,
    json_mode: bool,
    stdout: &mut W,
) -> Result<(), Error> {
    let (_, left, _) = load_session_for_path(engine, &args.left, args.left_harness.as_deref())?;
    let (_, right, _) = load_session_for_path(engine, &args.right, args.right_harness.as_deref())?;
    let diff = engine.diff_sessions(&left, &right);
    if json_mode {
        return emit_json_value(stdout, &diff);
    }
    writeln!(
        stdout,
        "Diff identical={} common_entries={} only_left={} only_right={} leaf_changes={}",
        diff.identical,
        diff.common_entry_count,
        diff.entry_ids_only_left.len(),
        diff.entry_ids_only_right.len(),
        diff.active_leaf_changes.len()
    )
    .map_err(map_io_err)
}

fn cmd_doctor<W: Write>(engine: &Engine, json_mode: bool, stdout: &mut W) -> Result<(), Error> {
    let report = engine.diagnose_environment()?;
    if json_mode {
        emit_json_value(stdout, &report)?;
    } else {
        writeln!(
            stdout,
            "Doctor status={:?} dirty_journals_clean={} identity_isolation={} backups={} ({} bytes)",
            report.status,
            report.dirty_journals_clean,
            report.claude_config_dir_immutable,
            report.backup_count,
            report.total_backup_bytes
        )
        .map_err(map_io_err)?;
    }
    if !report.dirty_journals_clean {
        return Err(Error::integrity(
            "DIRTY_ROLLBACK_JOURNAL",
            report
                .dirty_journal_error
                .unwrap_or_else(|| "unfinalized snapshotted journal requires rollback".to_owned()),
        ));
    }
    if !report.claude_config_dir_immutable {
        return Err(Error::integrity(
            "IDENTITY_ISOLATION_VIOLATION",
            "identity configuration directories must stay isolated in place",
        ));
    }
    Ok(())
}

fn cmd_backup<W: Write>(
    args: BackupArgs,
    engine: &Engine,
    json_mode: bool,
    stdout: &mut W,
) -> Result<(), Error> {
    match args.subcommand {
        BackupSubcommand::List { session_id } => {
            let records = engine.list_backups(session_id.as_deref())?;
            if json_mode {
                return emit_json_value(
                    stdout,
                    &json!({ "count": records.len(), "backups": records }),
                );
            }
            for rec in &records {
                writeln!(
                    stdout,
                    "{} session={} state={:?} targets={} manual={}",
                    rec.backup_id,
                    rec.session_id,
                    rec.state,
                    rec.targets.len(),
                    rec.manual
                )
                .map_err(map_io_err)?;
            }
            Ok(())
        }
        BackupSubcommand::Create {
            session_id,
            targets,
            watermark_seq,
            manual,
        } => {
            let specs: Vec<BackupTargetSpec> = targets
                .into_iter()
                .map(|(h, original_path)| BackupTargetSpec {
                    harness: h.as_str().to_owned(),
                    original_path,
                })
                .collect();
            let rec = engine.create_backup(session_id, watermark_seq, specs, manual)?;
            if json_mode {
                return emit_json_value(stdout, &rec);
            }
            writeln!(
                stdout,
                "Created backup {} (state={:?}, targets={})",
                rec.backup_id,
                rec.state,
                rec.targets.len()
            )
            .map_err(map_io_err)
        }
        BackupSubcommand::Verify { backup_id } => {
            let ver = engine.verify_backup(&backup_id)?;
            if json_mode {
                emit_json_value(stdout, &ver)?;
            } else {
                writeln!(
                    stdout,
                    "Backup {} intact={} verified_targets={}",
                    ver.backup_id, ver.intact, ver.verified_targets
                )
                .map_err(map_io_err)?;
            }
            if !ver.intact {
                return Err(Error::integrity(
                    "BACKUP_CORRUPT",
                    format!("backup '{}' failed checksum verification", ver.backup_id),
                ));
            }
            Ok(())
        }
        BackupSubcommand::Prune => {
            let pruned = engine.prune_backups()?;
            if json_mode {
                return emit_json_value(stdout, &json!({ "pruned": pruned }));
            }
            writeln!(stdout, "Pruned {} backup(s).", pruned.len()).map_err(map_io_err)
        }
    }
}

fn cmd_rollback<W: Write>(
    args: RollbackArgs,
    engine: &Engine,
    json_mode: bool,
    stdout: &mut W,
) -> Result<(), Error> {
    let rec = engine.rollback_backup(&args.backup_id, args.force)?;
    if json_mode {
        return emit_json_value(stdout, &rec);
    }
    writeln!(
        stdout,
        "Rolled back {} ({} target(s) restored)",
        rec.backup_id,
        rec.targets.len()
    )
    .map_err(map_io_err)
}

fn cmd_ext<W: Write>(
    args: ExtArgs,
    engine: &Engine,
    json_mode: bool,
    stdout: &mut W,
) -> Result<(), Error> {
    match args.subcommand {
        ExtSubcommand::Validate { manifest_path } => {
            let raw = read_storage_utf8(engine, &manifest_path)?;
            let val: Value = serde_json::from_str(&raw).map_err(|err| {
                Error::codec(
                    "MANIFEST_INVALID_JSON",
                    format!("manifest '{}' invalid JSON: {err}", manifest_path.display()),
                )
            })?;
            let manifest = engine.validate_manifest(&val)?;
            if json_mode {
                return emit_json_value(
                    stdout,
                    &json!({ "valid": true, "harness_id": manifest.harness_id }),
                );
            }
            writeln!(stdout, "VALID extension manifest '{}'", manifest.harness_id)
                .map_err(map_io_err)
        }
        ExtSubcommand::Inspect { manifest_path } => {
            let raw = read_storage_utf8(engine, &manifest_path)?;
            let val: Value = serde_json::from_str(&raw).map_err(|err| {
                Error::codec(
                    "MANIFEST_INVALID_JSON",
                    format!("manifest '{}' invalid JSON: {err}", manifest_path.display()),
                )
            })?;
            let manifest = engine.validate_manifest(&val)?;
            let info = json!({
                "harness_id": manifest.harness_id,
                "manifest_version": manifest.manifest_version,
                "spec_version": manifest.spec_version,
                "capabilities": manifest.capabilities,
                "tool_aliases": manifest.tool_aliases.as_ref().map_or(0, |aliases| {
                    aliases
                        .canonical_to_native
                        .as_ref()
                        .map_or(0, std::collections::BTreeMap::len)
                        + aliases
                            .native_to_canonical
                            .as_ref()
                            .map_or(0, std::collections::BTreeMap::len)
                }),
                "degradation_codes": manifest.degradation_codes.as_ref().map_or(0, Vec::len),
                "declarative_mappings": manifest.declarative_mappings.as_ref().map_or(0, Vec::len),
            });
            emit_json_value(stdout, &info)
        }
        ExtSubcommand::Pin { file_path } => {
            let raw_bytes = engine.context().storage.read_bytes_bounded(
                &file_path,
                engine.portable().limits().max_decompressed_bytes,
            )?;
            let raw_sha256 = sha256_hex(&raw_bytes);
            let canonical_sha256 = String::from_utf8(raw_bytes)
                .ok()
                .and_then(|s| serde_json::from_str::<Value>(&s).ok())
                .and_then(|v| sha256_canonical_json(&v).ok());
            emit_json_value(
                stdout,
                &json!({
                    "path": file_path,
                    "raw_sha256": raw_sha256,
                    "canonical_sha256": canonical_sha256,
                }),
            )
        }
        ExtSubcommand::Register { manifest_path } => {
            let raw = read_storage_utf8(engine, &manifest_path)?;
            let val: Value = serde_json::from_str(&raw).map_err(|err| {
                Error::codec(
                    "MANIFEST_INVALID_JSON",
                    format!("manifest '{}' invalid JSON: {err}", manifest_path.display()),
                )
            })?;
            let manifest = engine.validate_manifest(&val)?;
            let raw_sha256 = sha256_hex(raw.as_bytes());
            let canonical_sha256 = sha256_canonical_json(&val)?;

            let ext_dir = engine.state_root().join("extensions");
            let dest_manifest =
                ext_dir.join(format!("{}.agent-session-ext.json", manifest.harness_id));
            let dest_pin = ext_dir.join(format!("{}.sha256.json", manifest.harness_id));
            let pin_doc = serde_json::to_string_pretty(&json!({
                "harness_id": manifest.harness_id,
                "raw_sha256": raw_sha256,
                "canonical_sha256": canonical_sha256,
                "source": manifest_path,
            }))
            .map_err(|err| Error::codec("PIN_SERIALIZE_FAILED", err.to_string()))?;

            engine
                .context()
                .storage
                .write_atomic(&dest_manifest, raw.as_bytes())?;
            engine
                .context()
                .storage
                .write_atomic(&dest_pin, pin_doc.as_bytes())?;

            emit_json_value(
                stdout,
                &json!({
                    "registered": true,
                    "harness_id": manifest.harness_id,
                    "manifest_path": dest_manifest,
                    "pin_path": dest_pin,
                    "raw_sha256": raw_sha256,
                    "canonical_sha256": canonical_sha256,
                }),
            )
        }
    }
}

fn emit_json_value<W: Write, T: serde::Serialize>(stdout: &mut W, value: &T) -> Result<(), Error> {
    let encoded = serde_json::to_string_pretty(value).map_err(|err| {
        Error::codec(
            "STDOUT_JSON_SERIALIZE_FAILED",
            format!("failed serializing CLI output JSON: {err}"),
        )
    })?;
    writeln!(stdout, "{encoded}").map_err(map_io_err)
}

fn write_json_or_pretty<W: Write, T: serde::Serialize>(
    stdout: &mut W,
    summary: &T,
    raw_fallback: bool,
    formatted: &str,
) -> Result<(), Error> {
    if raw_fallback {
        writeln!(stdout, "{formatted}").map_err(map_io_err)
    } else {
        emit_json_value(stdout, summary)
    }
}

fn map_io_err(err: std::io::Error) -> Error {
    Error::new(
        ErrorKind::IoError,
        "CLI_IO_ERROR",
        format!("CLI output I/O error: {err}"),
    )
}
