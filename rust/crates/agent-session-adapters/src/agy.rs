//! Native Google Antigravity (`agy`) adapter handling binary `.pb` wire containers,
//! `annotations/<id>.pbtxt`, `brain/<id>/*.md` artifacts, and `.system_generated/logs/transcript_full.jsonl`
//! untruncated resolution overrides.

use crate::traits::{
    AdapterContext, AdapterWriteOptions, AdapterWriteOutcome, CustomAdapter, DiscoveredSession,
    collect_live_files_recursive, commit_atomic_files,
};
use agent_session_codecs::{
    AgyBrainArtifact, AgyIndexedBlob, AgyNativeBundle, AgyStepRecord, CodecDecodeOutput,
    ProtoMessage, WireValue, decode_agy, encode_agy,
};
use agent_session_schema::{AgentSession, BuiltinHarness, Error, HarnessName};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Native adapter for Google Antigravity binary `.pb` trajectories and sidecars.
#[derive(Debug, Clone, Default)]
pub struct AgyAdapter;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AgyMetaSidecar {
    #[serde(default)]
    app_data_dir: Option<String>,
    #[serde(default)]
    surface: Option<String>,
    #[serde(default)]
    trajectory_meta: Option<Map<String, Value>>,
    #[serde(default)]
    summary_row: Option<Map<String, Value>>,
    #[serde(default)]
    gen_metadata_blobs: Vec<AgyIndexedBlob>,
    #[serde(default)]
    executor_metadata_blobs: Vec<AgyIndexedBlob>,
    #[serde(default)]
    parent_references_blobs: Vec<AgyIndexedBlob>,
    #[serde(default)]
    trajectory_metadata_blob: Option<Vec<u8>>,
    #[serde(default)]
    battle_mode_infos_blobs: Vec<AgyIndexedBlob>,
    #[serde(default)]
    has_truncated_mirror: bool,
    #[serde(default)]
    steps: Vec<AgyStepMeta>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct AgyStepMeta {
    step_index: u64,
    #[serde(default)]
    native_id: Option<String>,
    step_type: String,
    #[serde(default)]
    timestamp: Option<String>,
    #[serde(default)]
    completed_at: Option<String>,
    #[serde(default)]
    stream_id: Option<String>,
    #[serde(default)]
    payload: Option<Map<String, Value>>,
    #[serde(default)]
    transcript_full_override: Option<Value>,
}

struct AgyLayout {
    conv_id: String,
    pb_path: PathBuf,
    meta_path: PathBuf,
    annotations_path: PathBuf,
    brain_dir: PathBuf,
    transcript_full_path: PathBuf,
    app_root: PathBuf,
}

fn resolve_agy_layout(target: &Path) -> AgyLayout {
    let (conv_id, pb_path, conv_dir) = if target.extension().and_then(|s| s.to_str()) == Some("pb")
    {
        let cid = target
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("agy-conv")
            .to_owned();
        let dir = target
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .to_path_buf();
        (cid, target.to_path_buf(), dir)
    } else {
        let cid = target
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("agy-conv")
            .to_owned();
        (cid.clone(), target.join("steps.pb"), target.to_path_buf())
    };

    let app_root = if conv_dir.file_name().and_then(|s| s.to_str()) == Some("conversations") {
        conv_dir.parent().unwrap_or(&conv_dir).to_path_buf()
    } else {
        conv_dir.clone()
    };

    let meta_path = conv_dir.join(format!("{conv_id}.meta.json"));
    let annotations_path = app_root
        .join("annotations")
        .join(format!("{conv_id}.pbtxt"));
    let brain_dir = app_root.join("brain").join(&conv_id);
    let transcript_full_path = brain_dir
        .join(".system_generated")
        .join("logs")
        .join("transcript_full.jsonl");

    AgyLayout {
        conv_id,
        pb_path,
        meta_path,
        annotations_path,
        brain_dir,
        transcript_full_path,
        app_root,
    }
}

fn load_transcript_full_overrides(path: &Path, ctx: &AdapterContext) -> BTreeMap<u64, Value> {
    let mut map = BTreeMap::new();
    let Ok(bytes) = ctx
        .storage
        .read_bytes_bounded(path, ctx.limits.max_decompressed_bytes)
    else {
        return map;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return map;
    };
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(val) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if let Some(step_idx) = val.get("step_index").and_then(Value::as_u64) {
            let ov = val
                .get("override")
                .cloned()
                .or_else(|| val.get("text").cloned())
                .unwrap_or(val);
            map.insert(step_idx, ov);
        }
    }
    map
}

impl CustomAdapter for AgyAdapter {
    fn harness(&self) -> HarnessName {
        HarnessName::Builtin(BuiltinHarness::Agy)
    }

    fn discover(
        &self,
        roots: &[PathBuf],
        ctx: &AdapterContext,
    ) -> Result<Vec<DiscoveredSession>, Error> {
        let search_roots = if roots.is_empty() {
            std::env::var_os("HOME")
                .map(|h| {
                    let base = PathBuf::from(h).join(".gemini");
                    vec![
                        base.join("antigravity-cli").join("conversations"),
                        base.join("antigravity").join("conversations"),
                    ]
                })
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
            if !name.ends_with(".pb") {
                continue;
            }
            let meta = ctx.storage.metadata_len_mtime(&path).ok();
            let conv_id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("agy-conv")
                .to_owned();
            discovered.push(DiscoveredSession {
                harness: self.harness(),
                native_session_id: conv_id,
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
        let layout = resolve_agy_layout(target);
        let pb_bytes = ctx
            .storage
            .read_bytes_bounded(&layout.pb_path, ctx.limits.max_decompressed_bytes)?;
        let container = ProtoMessage::decode(&pb_bytes, &ctx.limits)?;
        let raw_step_slices = container.all_bytes(1);
        let raw_summary_protobuf = container
            .all_bytes(2)
            .into_iter()
            .next()
            .map(<[u8]>::to_vec);

        let meta: AgyMetaSidecar = if ctx.storage.exists(&layout.meta_path) {
            let meta_bytes = ctx
                .storage
                .read_bytes_bounded(&layout.meta_path, ctx.limits.max_decompressed_bytes)?;
            serde_json::from_slice(&meta_bytes).map_err(|err| {
                Error::codec(
                    "AGY_META_PARSE_ERROR",
                    format!(
                        "invalid AGY meta sidecar '{}': {err}",
                        layout.meta_path.display()
                    ),
                )
            })?
        } else {
            AgyMetaSidecar::default()
        };

        let overrides = load_transcript_full_overrides(&layout.transcript_full_path, ctx);
        let step_count = raw_step_slices.len().max(meta.steps.len());
        let mut steps = Vec::with_capacity(step_count);
        for idx in 0..step_count {
            let raw_protobuf = raw_step_slices
                .get(idx)
                .map(|s| (*s).to_vec())
                .unwrap_or_default();
            let sm = meta.steps.get(idx);
            let step_index = sm.map_or(u64::try_from(idx).unwrap_or(u64::MAX), |s| s.step_index);
            let transcript_full_override = overrides
                .get(&step_index)
                .cloned()
                .or_else(|| sm.and_then(|s| s.transcript_full_override.clone()));
            steps.push(AgyStepRecord {
                step_index,
                native_id: sm.and_then(|s| s.native_id.clone()),
                step_type: sm
                    .map(|s| s.step_type.clone())
                    .unwrap_or_else(|| "GENERIC".to_owned()),
                timestamp: sm.and_then(|s| s.timestamp.clone()),
                completed_at: sm.and_then(|s| s.completed_at.clone()),
                stream_id: sm.and_then(|s| s.stream_id.clone()),
                raw_protobuf,
                payload: sm.and_then(|s| s.payload.clone()),
                transcript_full_override,
            });
        }

        let annotation_title_pbtxt = if ctx.storage.exists(&layout.annotations_path) {
            let b = ctx
                .storage
                .read_bytes_bounded(&layout.annotations_path, ctx.limits.max_frame_bytes)?;
            Some(String::from_utf8(b).map_err(|err| {
                Error::codec(
                    "AGY_PBTXT_INVALID_UTF8",
                    format!(
                        "invalid UTF-8 in '{}': {err}",
                        layout.annotations_path.display()
                    ),
                )
            })?)
        } else {
            None
        };

        let mut brain_artifacts = Vec::new();
        if ctx.storage.exists(&layout.brain_dir)
            && let Ok(files) =
                collect_live_files_recursive(std::slice::from_ref(&layout.brain_dir), &*ctx.storage)
        {
            for bf in files {
                let Some(ext) = bf.extension().and_then(|s| s.to_str()) else {
                    continue;
                };
                if ext != "md" {
                    continue;
                }
                let content_bytes = ctx
                    .storage
                    .read_bytes_bounded(&bf, ctx.limits.max_decompressed_bytes)?;
                let content = String::from_utf8(content_bytes).map_err(|err| {
                    Error::codec(
                        "AGY_BRAIN_MD_INVALID_UTF8",
                        format!("invalid UTF-8 in '{}': {err}", bf.display()),
                    )
                })?;
                let rel = bf
                    .strip_prefix(&layout.app_root)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| bf.to_string_lossy().into_owned());
                let stem = bf
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("artifact");
                let artifact_type = (stem == "implementation_plan")
                    .then(|| "ARTIFACT_TYPE_IMPLEMENTATION_PLAN".to_owned());
                brain_artifacts.push(AgyBrainArtifact {
                    id: format!("art-{stem}"),
                    relative_path: rel,
                    artifact_type,
                    title: None,
                    status: None,
                    content,
                    timestamp: None,
                    metadata: None,
                });
            }
        }

        let bundle = AgyNativeBundle {
            conversation_id: Some(layout.conv_id),
            native_path: Some(layout.pb_path.to_string_lossy().into_owned()),
            cwd: None,
            app_data_dir: meta.app_data_dir,
            surface: meta.surface,
            trajectory_meta: meta.trajectory_meta,
            summary_row: meta.summary_row,
            raw_summary_protobuf,
            steps,
            gen_metadata_blobs: meta.gen_metadata_blobs,
            executor_metadata_blobs: meta.executor_metadata_blobs,
            parent_references_blobs: meta.parent_references_blobs,
            trajectory_metadata_blob: meta.trajectory_metadata_blob,
            battle_mode_infos_blobs: meta.battle_mode_infos_blobs,
            annotation_title_pbtxt,
            has_truncated_mirror: meta.has_truncated_mirror,
            brain_artifacts,
        };
        decode_agy(&bundle, &ctx.limits)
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
        let encoded = encode_agy(session, &lower_opts, &ctx.registry, &ctx.limits)?;
        let bundle = encoded.native;

        let layout = resolve_agy_layout(target);
        let mut container = ProtoMessage::default();
        let mut step_metas = Vec::with_capacity(bundle.steps.len());
        let mut transcript_overrides = Vec::new();

        for step in &bundle.steps {
            container.fields.push(agent_session_codecs::ProtoField {
                field_number: 1,
                wire_value: WireValue::LengthDelimited(step.raw_protobuf.clone()),
            });
            if let Some(ov) = &step.transcript_full_override
                && let Ok(line) = serde_json::to_string(&serde_json::json!({
                    "step_index": step.step_index,
                    "override": ov,
                }))
            {
                transcript_overrides.push(line);
            }
            step_metas.push(AgyStepMeta {
                step_index: step.step_index,
                native_id: step.native_id.clone(),
                step_type: step.step_type.clone(),
                timestamp: step.timestamp.clone(),
                completed_at: step.completed_at.clone(),
                stream_id: step.stream_id.clone(),
                payload: step.payload.clone(),
                transcript_full_override: None,
            });
        }
        if let Some(summary_bytes) = &bundle.raw_summary_protobuf {
            container.push_bytes(2, summary_bytes.clone());
        }

        let meta_sidecar = AgyMetaSidecar {
            app_data_dir: bundle.app_data_dir,
            surface: bundle.surface,
            trajectory_meta: bundle.trajectory_meta,
            summary_row: bundle.summary_row,
            gen_metadata_blobs: bundle.gen_metadata_blobs,
            executor_metadata_blobs: bundle.executor_metadata_blobs,
            parent_references_blobs: bundle.parent_references_blobs,
            trajectory_metadata_blob: bundle.trajectory_metadata_blob,
            battle_mode_infos_blobs: bundle.battle_mode_infos_blobs,
            has_truncated_mirror: bundle.has_truncated_mirror,
            steps: step_metas,
        };
        let meta_bytes = serde_json::to_vec_pretty(&meta_sidecar)
            .map_err(|err| Error::codec("AGY_META_ENCODE_ERROR", err.to_string()))?;

        let mut files = vec![
            (layout.pb_path, container.encode()),
            (layout.meta_path, meta_bytes),
        ];

        if let Some(pbtxt) = &bundle.annotation_title_pbtxt {
            files.push((layout.annotations_path, pbtxt.as_bytes().to_vec()));
        }
        if !transcript_overrides.is_empty() {
            files.push((
                layout.transcript_full_path,
                format!("{}\n", transcript_overrides.join("\n")).into_bytes(),
            ));
        }
        for art in &bundle.brain_artifacts {
            let file_name = Path::new(&art.relative_path)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("artifact.md");
            files.push((
                layout.brain_dir.join(file_name),
                art.content.as_bytes().to_vec(),
            ));
        }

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
