//! Native Pi coding agent adapter (`~/.pi/agent/sessions`, `v1`/`v2`/`v3` JSONL trees).

use crate::traits::{
    AdapterContext, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter, DiscoveredSession,
    collect_live_files_recursive, commit_atomic_files,
};
use agent_session_codecs::{CodecDecodeOutput, PiNativeBundle, decode_pi, encode_pi};
use agent_session_schema::{AgentSession, BuiltinHarness, Error, HarnessName};
use std::path::{Path, PathBuf};

/// Native adapter for Pi JSONL tree sessions.
#[derive(Debug, Clone, Default)]
pub struct PiAdapter;

impl CustomAdapter for PiAdapter {
    fn harness(&self) -> HarnessName {
        HarnessName::Builtin(BuiltinHarness::Pi)
    }

    fn discover(
        &self,
        roots: &[PathBuf],
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let search_roots = if roots.is_empty() {
            std::env::var_os("HOME")
                .map(|h| vec![PathBuf::from(h).join(".pi").join("agent").join("sessions")])
                .unwrap_or_default()
        } else {
            roots.to_vec()
        };
        let files = collect_live_files_recursive(&search_roots, &*ctx.storage)?;
        let mut discovered = Vec::new();
        for path in files {
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if !name.ends_with(".jsonl") {
                continue;
            }
            let meta = ctx.storage.metadata_len_mtime(&path).ok();
            let native_id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("pi-session")
                .to_owned();
            discovered.push(DiscoveredSession {
                harness: self.harness(),
                native_session_id: native_id,
                path,
                identity_id: None,
                updated_at_unix_secs: meta.map(|(_, m)| m),
                size_bytes: meta.map(|(len, _)| len),
                is_compressed: false,
            });
        }
        Ok(discovered)
    }

    fn read(&self, target: &Path, ctx: &AdapterContext) -> Result<CodecDecodeOutput, Error> {
        let bytes = ctx
            .storage
            .read_bytes_bounded(target, ctx.limits.max_decompressed_bytes)?;
        let main_jsonl = String::from_utf8(bytes).map_err(|err| {
            Error::codec(
                "PI_INVALID_UTF8",
                format!(
                    "pi session '{}' contains invalid UTF-8: {err}",
                    target.display()
                ),
            )
        })?;
        let native_id = target
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_owned);
        let bundle = PiNativeBundle {
            main_jsonl,
            native_session_id: native_id,
            native_path: Some(target.to_string_lossy().into_owned()),
            cwd: None,
        };
        decode_pi(&bundle, &ctx.limits)
    }

    fn write(
        &self,
        session: &AgentSession,
        target: &Path,
        opts: &AdapterWriteOptions,
        ctx: &AdapterContext,
    ) -> Result<AdapterWriteOutcome, Error> {
        let mut lower_opts = opts.lower_options.clone();
        lower_opts.target_harness = self.harness();
        let encoded = encode_pi(session, &lower_opts, &ctx.registry, &ctx.limits)?;
        let files = vec![(target.to_path_buf(), encoded.native.main_jsonl.into_bytes())];
        let watermark_seq = session.entries.last().map(|e| e.base().seq);
        commit_atomic_files(
            &session.session.id,
            &self.harness(),
            watermark_seq,
            &files,
            opts,
            encoded.fidelity_report,
            ctx,
        )
    }
}
