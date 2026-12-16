//! Offline-only declarative `crossmap` executor, `HarnessExtensionManifest` registry,
//! bidirectional tool alias resolver, and `required: true` extension guard.

use crate::codec::{CodecHook, build_codec_registry};
use crate::convert::{serde_to_shape, shape_to_serde};
use agent_session_schema::{
    AgentSession, CanonicalToolName, DeclarativeMappingDirection, DeclarativeMappingEngine,
    DeclarativeMappingScope, EntryOrigin, Error, ExtensionRegistry, ExtensionToolMapping,
    HarnessExtensionManifest, ResourceLimits, StringOrVec,
};
use crossmap::{
    CodecRegistry, CrossmapError, Crosswalk, compile_crosswalk, decode_with_codecs,
    encode_with_codecs, parse_crosswalk, validate_crosswalk_with_codecs,
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;
use std::sync::Arc;

/// A compiled, offline-validated `crossmap` rule bound to one extension harness and IR scope.
#[derive(Debug, Clone)]
pub struct CompiledCrosswalkSpec {
    /// Extension harness identifier owning this mapping.
    pub harness_id: String,
    /// Target IR granularity scope (`session`, `entry`, `harness_state`, `tool_call`).
    pub scope: DeclarativeMappingScope,
    /// Declared directionality (`bidirectional`, `import`, `export`).
    pub direction: DeclarativeMappingDirection,
    /// Origin label (`inline` or staged `spec_uri`) for diagnostics.
    pub source_label: String,
    crosswalk: Arc<Crosswalk>,
}

impl CompiledCrosswalkSpec {
    /// Returns a reference to the compiled `crossmap::Crosswalk`.
    #[must_use]
    pub fn crosswalk(&self) -> &Crosswalk {
        &self.crosswalk
    }

    fn allows_import(&self) -> bool {
        matches!(
            self.direction,
            DeclarativeMappingDirection::Bidirectional | DeclarativeMappingDirection::Import
        )
    }

    fn allows_export(&self) -> bool {
        matches!(
            self.direction,
            DeclarativeMappingDirection::Bidirectional | DeclarativeMappingDirection::Export
        )
    }
}

fn map_crossmap_error(err: CrossmapError, context: &str) -> Error {
    match err {
        CrossmapError::Syntax { .. } | CrossmapError::Structure { .. } => {
            Error::validation("CROSSMAP_INVALID_SPEC", format!("{context}: {err}"))
        }
        CrossmapError::WhenEvaluation { .. } => {
            Error::validation("CROSSMAP_WHEN_EVAL_ERROR", format!("{context}: {err}"))
        }
        CrossmapError::RuleApplication { .. } | CrossmapError::RoundTripMismatch { .. } => {
            Error::codec("CROSSMAP_EXECUTION_ERROR", format!("{context}: {err}"))
        }
    }
}

/// Offline registry compiling `HarnessExtensionManifest` tool aliases and `crossmap`
/// declarative mappings with custom [`CodecHook`] support.
#[derive(Clone, Default)]
pub struct DeclarativeMapper {
    limits: ResourceLimits,
    manifests: BTreeMap<String, HarnessExtensionManifest>,
    staged_specs: BTreeMap<String, Value>,
    custom_codecs: Vec<Arc<dyn CodecHook>>,
    compiled_by_harness: BTreeMap<String, Vec<CompiledCrosswalkSpec>>,
}

impl std::fmt::Debug for DeclarativeMapper {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeclarativeMapper")
            .field("limits", &self.limits)
            .field("manifests", &self.manifests.keys().collect::<Vec<_>>())
            .field(
                "staged_specs",
                &self.staged_specs.keys().collect::<Vec<_>>(),
            )
            .field("compiled_harnesses", &self.compiled_by_harness.len())
            .finish()
    }
}

impl DeclarativeMapper {
    /// Creates an empty offline [`DeclarativeMapper`] with canonical [`ResourceLimits`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an empty [`DeclarativeMapper`] enforcing custom [`ResourceLimits`].
    #[must_use]
    pub fn with_limits(limits: ResourceLimits) -> Self {
        Self {
            limits,
            ..Self::default()
        }
    }

    /// Returns active [`ResourceLimits`].
    #[must_use]
    pub const fn limits(&self) -> &ResourceLimits {
        &self.limits
    }

    /// Stages a declarative crosswalk specification in memory under `spec_uri` so manifest
    /// registration remains strictly offline (never performing HTTP fetches).
    pub fn stage_spec(
        &mut self,
        spec_uri: impl Into<String>,
        spec_json: Value,
    ) -> Result<(), Error> {
        let uri = spec_uri.into();
        let shape = serde_to_shape(&spec_json, &self.limits)?;
        parse_crosswalk(&shape)
            .map_err(|err| map_crossmap_error(err, &format!("staged spec '{uri}'")))?;
        self.staged_specs.insert(uri, spec_json);
        Ok(())
    }

    /// Registers a custom bidirectional [`CodecHook`] and re-validates compiled specs if present.
    pub fn register_custom_codec<C: CodecHook>(&mut self, codec: C) -> &mut Self {
        self.custom_codecs.push(Arc::new(codec));
        self
    }

    /// Returns the codec registry containing built-in codecs, all registered manifest
    /// `tool_alias:<harness_id>` codecs, and custom caller hooks.
    #[must_use]
    pub fn codec_registry(&self) -> CodecRegistry {
        let tool_pairs: Vec<(&str, &ExtensionToolMapping)> = self
            .manifests
            .iter()
            .filter_map(|(id, m)| {
                m.tool_aliases
                    .as_ref()
                    .map(|aliases| (id.as_str(), aliases))
            })
            .collect();
        build_codec_registry(&self.custom_codecs, &tool_pairs, &self.limits)
    }

    /// Registers a [`HarnessExtensionManifest`], resolves any declared `crossmap` specs offline,
    /// validates structure and referenced codec hooks, and caches compiled specs.
    ///
    /// Hard-fails with [`agent_session_schema::ErrorKind::ValidationError`] if any `spec_uri` was
    /// not pre-staged locally via [`Self::stage_spec`].
    pub fn register_manifest(&mut self, manifest: HarnessExtensionManifest) -> Result<(), Error> {
        let harness_id = manifest.harness_id.as_str().to_owned();
        let mut tool_pairs: Vec<(&str, &ExtensionToolMapping)> = self
            .manifests
            .iter()
            .filter_map(|(id, m)| {
                m.tool_aliases
                    .as_ref()
                    .map(|aliases| (id.as_str(), aliases))
            })
            .collect();
        if let Some(aliases) = &manifest.tool_aliases {
            tool_pairs.push((harness_id.as_str(), aliases));
        }
        let codec_reg = build_codec_registry(&self.custom_codecs, &tool_pairs, &self.limits);

        let mut compiled_list = Vec::new();
        if let Some(mappings) = &manifest.declarative_mappings {
            for (idx, mapping) in mappings.iter().enumerate() {
                if mapping.engine != DeclarativeMappingEngine::Crossmap {
                    continue;
                }
                let (source_label, raw_spec) = match (&mapping.spec_inline, &mapping.spec_uri) {
                    (Some(inline_map), _) => (
                        format!("{harness_id}:inline[{idx}]"),
                        Value::Object(inline_map.clone()),
                    ),
                    (None, Some(uri)) => {
                        let staged = self.staged_specs.get(uri).ok_or_else(|| {
                            Error::validation(
                                "UNSTAGED_MAPPING_SPEC_URI",
                                format!(
                                    "declarative mapping spec_uri '{uri}' for '{harness_id}' is not staged locally (implicit network fetches are forbidden)"
                                ),
                            )
                            .with_path(format!("/declarative_mappings/{idx}/spec_uri"))
                        })?;
                        (uri.clone(), staged.clone())
                    }
                    (None, None) => {
                        return Err(Error::validation(
                            "MISSING_MAPPING_SPEC",
                            format!(
                                "crossmap rule [{idx}] on '{harness_id}' must supply spec_inline or spec_uri"
                            ),
                        )
                        .with_path(format!("/declarative_mappings/{idx}")));
                    }
                };
                let shape = serde_to_shape(&raw_spec, &self.limits)?;
                let crosswalk = parse_crosswalk(&shape)
                    .map_err(|err| map_crossmap_error(err, &source_label))?;
                let issues = validate_crosswalk_with_codecs(&crosswalk, &codec_reg);
                if !issues.is_empty() {
                    let msg = issues
                        .iter()
                        .map(|i| format!("[rule {}] {}", i.rule_index, i.message))
                        .collect::<Vec<_>>()
                        .join("; ");
                    return Err(Error::validation(
                        "CROSSMAP_STRUCTURE_ERROR",
                        format!("crosswalk '{source_label}' failed validation: {msg}"),
                    ));
                }
                compile_crosswalk(&crosswalk)
                    .map_err(|err| map_crossmap_error(err, &source_label))?;
                compiled_list.push(CompiledCrosswalkSpec {
                    harness_id: harness_id.clone(),
                    scope: mapping.scope,
                    direction: mapping.direction,
                    source_label,
                    crosswalk: Arc::new(crosswalk),
                });
            }
        }

        self.manifests.insert(harness_id.clone(), manifest);
        self.compiled_by_harness.insert(harness_id, compiled_list);
        Ok(())
    }

    /// Returns whether a manifest for `harness_id` has been registered.
    #[must_use]
    pub fn contains_manifest(&self, harness_id: &str) -> bool {
        self.manifests.contains_key(harness_id)
    }

    /// Returns the registered [`HarnessExtensionManifest`] for `harness_id` if present.
    #[must_use]
    pub fn get_manifest(&self, harness_id: &str) -> Option<&HarnessExtensionManifest> {
        self.manifests.get(harness_id)
    }

    /// Returns all compiled crosswalk specs registered for `harness_id`.
    pub fn compiled_specs(&self, harness_id: &str) -> Option<&[CompiledCrosswalkSpec]> {
        self.compiled_by_harness.get(harness_id).map(Vec::as_slice)
    }

    fn find_spec(
        &self,
        harness_id: &str,
        scope: DeclarativeMappingScope,
        for_import: bool,
    ) -> Result<&CompiledCrosswalkSpec, Error> {
        let specs = self.compiled_by_harness.get(harness_id).ok_or_else(|| {
            Error::validation(
                "UNREGISTERED_EXTENSION_MANIFEST",
                format!("no manifest registered in DeclarativeMapper for '{harness_id}'"),
            )
        })?;
        specs
            .iter()
            .find(|s| {
                s.scope == scope
                    && if for_import {
                        s.allows_import()
                    } else {
                        s.allows_export()
                    }
            })
            .ok_or_else(|| {
                Error::validation(
                    "MISSING_DIRECTIONAL_CROSSWALK",
                    format!(
                        "no crossmap rule matching scope {:?} and direction {} for '{harness_id}'",
                        scope,
                        if for_import { "import" } else { "export" }
                    ),
                )
            })
    }

    /// Maps a decoded native JSON record into canonical IR JSON shape using the extension's
    /// registered `crossmap` specification for `scope`.
    pub fn map_native_to_ir(
        &self,
        harness_id: &str,
        scope: DeclarativeMappingScope,
        native_doc: &Value,
    ) -> Result<Value, Error> {
        let spec = self.find_spec(harness_id, scope, true)?;
        let shape_in = serde_to_shape(native_doc, &self.limits)?;
        let codecs = self.codec_registry();
        let shape_out = encode_with_codecs(&spec.crosswalk, &shape_in, &codecs)
            .map_err(|err| map_crossmap_error(err, &spec.source_label))?;
        shape_to_serde(&shape_out, &self.limits)
    }

    /// Maps a canonical IR JSON record back into native JSON shape using the inverse of the
    /// extension's registered `crossmap` specification for `scope`.
    pub fn map_ir_to_native(
        &self,
        harness_id: &str,
        scope: DeclarativeMappingScope,
        ir_doc: &Value,
    ) -> Result<Value, Error> {
        let spec = self.find_spec(harness_id, scope, false)?;
        let shape_in = serde_to_shape(ir_doc, &self.limits)?;
        let codecs = self.codec_registry();
        let shape_out = decode_with_codecs(&spec.crosswalk, &shape_in, &codecs)
            .map_err(|err| map_crossmap_error(err, &spec.source_label))?;
        shape_to_serde(&shape_out, &self.limits)
    }

    /// Resolves a native tool identifier into its canonical [`CanonicalToolName`] using the
    /// registered manifest's `tool_aliases.native_to_canonical` table.
    #[must_use]
    pub fn resolve_tool_to_canonical(
        &self,
        harness_id: &str,
        native_tool: &str,
    ) -> Option<CanonicalToolName> {
        self.manifests
            .get(harness_id)?
            .tool_aliases
            .as_ref()?
            .native_to_canonical
            .as_ref()?
            .get(native_tool)
            .cloned()
    }

    /// Resolves a canonical tool name string into its primary native tool identifier using the
    /// registered manifest's `tool_aliases.canonical_to_native` table.
    #[must_use]
    pub fn resolve_tool_to_native(&self, harness_id: &str, canonical_tool: &str) -> Option<String> {
        let target = self
            .manifests
            .get(harness_id)?
            .tool_aliases
            .as_ref()?
            .canonical_to_native
            .as_ref()?
            .get(canonical_tool)?;
        match target {
            StringOrVec::Single(s) => Some(s.clone()),
            StringOrVec::Many(list) => list.first().cloned(),
        }
    }
}

/// Checks `session.extensions` declarations against `mapper` and optional `schema_registry`,
/// returning names of unknown optional extensions (`required != Some(true)`) while failing with
/// [`agent_session_schema::ErrorKind::RequiredExtensionRefusal`] if any unregistered extension
/// sets `required: true` unless `allow_lossy_override` is `true`.
pub fn enforce_required_extensions(
    session: &AgentSession,
    mapper: &DeclarativeMapper,
    schema_registry: Option<&ExtensionRegistry>,
    allow_lossy_override: bool,
) -> Result<Vec<String>, Error> {
    let Some(extensions) = &session.extensions else {
        return Ok(Vec::new());
    };
    let mut optional_unknown = Vec::new();
    for (ext_name, decl) in extensions {
        let ext_id = ext_name.as_str();
        let known = mapper.contains_manifest(ext_id)
            || schema_registry.is_some_and(|reg| reg.get_manifest(ext_id).is_some());
        if known {
            continue;
        }
        if decl.required.unwrap_or(false) && !allow_lossy_override {
            return Err(Error::required_extension(
                "REQUIRED_EXTENSION_UNREGISTERED",
                format!(
                    "session requires extension '{ext_id}' which is not registered in mapper or schema registry"
                ),
            )
            .with_path(format!("/extensions/{ext_id}")));
        }
        optional_unknown.push(ext_id.to_owned());
    }
    Ok(optional_unknown)
}

/// Attaches a `residue` JSON object emitted by `crossmap` onto [`EntryOrigin::extra_fields`].
pub fn apply_entry_residue_to_origin(
    origin: &mut EntryOrigin,
    residue: &Value,
) -> Result<(), Error> {
    let Value::Object(map) = residue else {
        return Err(Error::validation(
            "INVALID_RESIDUE_OBJECT",
            "expected JSON object for entry residue payload",
        ));
    };
    let mut target = origin.extra_fields.take().unwrap_or_default();
    for (k, v) in map {
        target.insert(k.clone(), v.clone());
    }
    if !target.is_empty() {
        origin.extra_fields = Some(target);
    }
    Ok(())
}

/// Extracts [`EntryOrigin::extra_fields`] back as a JSON object for `decode_with_codecs` replay.
#[must_use]
pub fn extract_entry_residue_from_origin(origin: &EntryOrigin) -> Value {
    let map: Map<String, Value> = origin.extra_fields.clone().unwrap_or_default();
    Value::Object(map)
}
