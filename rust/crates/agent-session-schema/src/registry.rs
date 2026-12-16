//! Offline extension schema & manifest registry with SHA-256 digest pinning.

use crate::canonical::{sha256_canonical_json, sha256_hex};
use crate::error::Error;
use crate::extension::HarnessExtensionManifest;
use crate::types::{
    CANONICAL_EXTENSION_SCHEMA_ID, CANONICAL_SESSION_SCHEMA_ID, CANONICAL_STREAM_SCHEMA_ID,
};
use jsonschema::{Retrieve, Uri};
use serde_json::Value;
use std::collections::BTreeMap;
use std::error::Error as StdError;
use std::fmt;

/// Embedded authoritative Draft 2020-12 core session schema (`agent-session.schema.json`).
pub const CORE_SESSION_SCHEMA_JSON: &str =
    include_str!("../../../../schema/agent-session.schema.json");
/// Embedded authoritative Draft 2020-12 stream frame schema (`agent-session-stream.schema.json`).
pub const CORE_STREAM_SCHEMA_JSON: &str =
    include_str!("../../../../schema/agent-session-stream.schema.json");
/// Embedded authoritative Draft 2020-12 extension manifest schema (`agent-session-extension.schema.json`).
pub const CORE_EXTENSION_SCHEMA_JSON: &str =
    include_str!("../../../../schema/agent-session-extension.schema.json");

#[derive(Debug)]
struct OfflineRetrieveError(String);

impl fmt::Display for OfflineRetrieveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl StdError for OfflineRetrieveError {}

/// Strictly offline [`jsonschema::Retrieve`] backed only by compiled-in core schemas
/// and explicitly staged extension schemas inside [`ExtensionRegistry`].
#[derive(Debug, Clone)]
pub struct OfflineSchemaRetriever {
    schemas: BTreeMap<String, Value>,
}

impl Retrieve for OfflineSchemaRetriever {
    fn retrieve(&self, uri: &Uri<String>) -> Result<Value, Box<dyn StdError + Send + Sync>> {
        let raw = uri.as_str();
        let base = raw.split('#').next().unwrap_or(raw);
        if let Some(doc) = self.schemas.get(base) {
            return Ok(doc.clone());
        }
        Err(Box::new(OfflineRetrieveError(format!(
            "implicit network/filesystem schema fetch forbidden offline for '{raw}'"
        ))))
    }
}

#[derive(Debug, Clone)]
struct RecordedDigests {
    canonical_sha256: String,
    raw_sha256: Option<String>,
}

impl RecordedDigests {
    fn matches(&self, expected: &str) -> bool {
        let normalized = expected.trim().to_ascii_lowercase();
        self.canonical_sha256 == normalized
            || self
                .raw_sha256
                .as_ref()
                .is_some_and(|raw| raw == &normalized)
    }
}

/// Offline registry holding compiled-in core schemas alongside user-staged
/// extension schemas, `HarnessExtensionManifest` bundles, and SHA-256 pins.
#[derive(Debug, Clone)]
pub struct ExtensionRegistry {
    schemas: BTreeMap<String, Value>,
    schema_digests: BTreeMap<String, RecordedDigests>,
    schema_pins: BTreeMap<String, String>,
    manifests: BTreeMap<String, HarnessExtensionManifest>,
    manifest_digests: BTreeMap<String, RecordedDigests>,
    manifest_pins: BTreeMap<String, String>,
}

impl Default for ExtensionRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ExtensionRegistry {
    /// Creates an [`ExtensionRegistry`] pre-populated with the three built-in
    /// Draft 2020-12 core schemas (`agent-session`, `agent-session-stream`, `agent-session-extension`).
    #[must_use]
    pub fn new() -> Self {
        let mut reg = Self {
            schemas: BTreeMap::new(),
            schema_digests: BTreeMap::new(),
            schema_pins: BTreeMap::new(),
            manifests: BTreeMap::new(),
            manifest_digests: BTreeMap::new(),
            manifest_pins: BTreeMap::new(),
        };
        let builtins = [
            (
                CANONICAL_SESSION_SCHEMA_ID,
                "agent-session.schema.json",
                CORE_SESSION_SCHEMA_JSON,
            ),
            (
                CANONICAL_STREAM_SCHEMA_ID,
                "agent-session-stream.schema.json",
                CORE_STREAM_SCHEMA_JSON,
            ),
            (
                CANONICAL_EXTENSION_SCHEMA_ID,
                "agent-session-extension.schema.json",
                CORE_EXTENSION_SCHEMA_JSON,
            ),
        ];
        for (canonical_uri, rel_name, text) in builtins {
            if let Ok(val) = serde_json::from_str::<Value>(text) {
                let raw_hex = sha256_hex(text.as_bytes());
                let canonical_hex = sha256_canonical_json(&val).unwrap_or_else(|_| raw_hex.clone());
                let digests = RecordedDigests {
                    canonical_sha256: canonical_hex,
                    raw_sha256: Some(raw_hex),
                };
                reg.schemas.insert(canonical_uri.to_owned(), val.clone());
                reg.schema_digests
                    .insert(canonical_uri.to_owned(), digests.clone());
                reg.schemas.insert(rel_name.to_owned(), val);
                reg.schema_digests.insert(rel_name.to_owned(), digests);
            }
        }
        reg
    }

    /// Pins a trusted lowercase SHA-256 hex digest for a schema URI before or after registration.
    pub fn pin_schema_sha256(&mut self, uri: impl Into<String>, sha256: impl Into<String>) {
        self.schema_pins
            .insert(uri.into(), sha256.into().trim().to_ascii_lowercase());
    }

    /// Pins a trusted lowercase SHA-256 hex digest for a manifest ID or alias URI.
    pub fn pin_manifest_sha256(&mut self, key: impl Into<String>, sha256: impl Into<String>) {
        self.manifest_pins
            .insert(key.into(), sha256.into().trim().to_ascii_lowercase());
    }

    /// Registers an offline JSON Schema value under `uri` (and its root `$id` if present),
    /// verifying against any pinned digest in [`ExtensionRegistry::pin_schema_sha256`].
    pub fn register_schema_value(
        &mut self,
        uri: impl Into<String>,
        schema: Value,
    ) -> Result<String, Error> {
        self.register_schema_inner(uri.into(), schema, None)
    }

    /// Parses and registers a schema from raw JSON text while preserving raw bytes digest
    /// alongside canonical JSON SHA-256 verification.
    pub fn register_schema_str(
        &mut self,
        uri: impl Into<String>,
        raw_json: &str,
        expected_sha256: Option<&str>,
    ) -> Result<Value, Error> {
        let value: Value = serde_json::from_str(raw_json).map_err(|err| {
            Error::codec(
                "INVALID_SCHEMA_JSON",
                format!("failed parsing schema JSON: {err}"),
            )
        })?;
        let raw_hex = sha256_hex(raw_json.as_bytes());
        let uri_str = uri.into();
        if let Some(expected) = expected_sha256 {
            self.pin_schema_sha256(uri_str.clone(), expected);
        }
        self.register_schema_inner(uri_str, value.clone(), Some(raw_hex))?;
        Ok(value)
    }

    fn register_schema_inner(
        &mut self,
        uri: String,
        schema: Value,
        raw_hex: Option<String>,
    ) -> Result<String, Error> {
        let canonical_hex = sha256_canonical_json(&schema)?;
        let digests = RecordedDigests {
            canonical_sha256: canonical_hex.clone(),
            raw_sha256: raw_hex,
        };
        let mut keys = vec![uri.clone()];
        if let Some(id) = schema.get("$id").and_then(Value::as_str)
            && !keys.iter().any(|k| k == id)
        {
            keys.push(id.to_owned());
        }
        for key in &keys {
            if let Some(expected) = self.schema_pins.get(key)
                && !digests.matches(expected)
            {
                return Err(Error::integrity(
                    "EXTENSION_SCHEMA_DIGEST_MISMATCH",
                    format!("schema digest mismatch for '{key}': expected {expected}"),
                ));
            }
        }
        for key in keys {
            self.schemas.insert(key.clone(), schema.clone());
            self.schema_digests.insert(key, digests.clone());
        }
        Ok(canonical_hex)
    }

    /// Registers an offline [`HarnessExtensionManifest`] under its `harness_id` and
    /// optional alias URI (such as `"./x-cursor.agent-session-ext.json"`), verifying
    /// any pinned digest.
    pub fn register_manifest(
        &mut self,
        alias_uri: Option<&str>,
        manifest: HarnessExtensionManifest,
    ) -> Result<(), Error> {
        let value = serde_json::to_value(&manifest).map_err(|err| {
            Error::validation(
                "MANIFEST_SERIALIZE_ERROR",
                format!("failed serializing extension manifest: {err}"),
            )
        })?;
        self.register_manifest_inner(alias_uri, manifest, &value, None)
    }

    /// Parses and registers a [`HarnessExtensionManifest`] from raw JSON text,
    /// optionally verifying an expected SHA-256 digest before activation.
    pub fn register_manifest_str(
        &mut self,
        alias_uri: Option<&str>,
        raw_json: &str,
        expected_sha256: Option<&str>,
    ) -> Result<HarnessExtensionManifest, Error> {
        let value: Value = serde_json::from_str(raw_json).map_err(|err| {
            Error::codec(
                "INVALID_MANIFEST_JSON",
                format!("failed parsing extension manifest JSON: {err}"),
            )
        })?;
        let manifest: HarnessExtensionManifest =
            serde_json::from_value(value.clone()).map_err(|err| {
                Error::validation(
                    "INVALID_MANIFEST_SHAPE",
                    format!("manifest does not match HarnessExtensionManifest shape: {err}"),
                )
            })?;
        let raw_hex = sha256_hex(raw_json.as_bytes());
        if let Some(expected) = expected_sha256 {
            self.pin_manifest_sha256(manifest.harness_id.as_str(), expected);
            if let Some(alias) = alias_uri {
                self.pin_manifest_sha256(alias, expected);
            }
        }
        self.register_manifest_inner(alias_uri, manifest.clone(), &value, Some(raw_hex))?;
        Ok(manifest)
    }

    fn register_manifest_inner(
        &mut self,
        alias_uri: Option<&str>,
        manifest: HarnessExtensionManifest,
        value: &Value,
        raw_hex: Option<String>,
    ) -> Result<(), Error> {
        let canonical_hex = sha256_canonical_json(value)?;
        let digests = RecordedDigests {
            canonical_sha256: canonical_hex,
            raw_sha256: raw_hex,
        };
        let mut keys = vec![manifest.harness_id.as_str().to_owned()];
        if let Some(alias) = alias_uri
            && !keys.iter().any(|k| k == alias)
        {
            keys.push(alias.to_owned());
        }
        for key in &keys {
            if let Some(expected) = self.manifest_pins.get(key)
                && !digests.matches(expected)
            {
                return Err(Error::integrity(
                    "EXTENSION_MANIFEST_DIGEST_MISMATCH",
                    format!("manifest digest mismatch for '{key}': expected {expected}"),
                ));
            }
        }
        for key in keys {
            self.manifests.insert(key.clone(), manifest.clone());
            self.manifest_digests.insert(key, digests.clone());
        }
        Ok(())
    }

    /// Looks up a registered schema JSON value by URI or `$id`.
    #[must_use]
    pub fn get_schema(&self, uri: &str) -> Option<&Value> {
        let base = uri.split('#').next().unwrap_or(uri);
        self.schemas.get(base)
    }

    /// Looks up a registered [`HarnessExtensionManifest`] by URI alias or harness ID.
    #[must_use]
    pub fn get_manifest(&self, key: &str) -> Option<&HarnessExtensionManifest> {
        self.manifests.get(key)
    }

    /// Verifies that a registered manifest matches an expected SHA-256 digest.
    pub fn verify_manifest_sha256(&self, key: &str, expected: &str) -> Result<(), Error> {
        let Some(digests) = self.manifest_digests.get(key) else {
            return Err(Error::validation(
                "EXTENSION_MANIFEST_UNRESOLVED",
                format!("manifest '{key}' is not registered in offline ExtensionRegistry"),
            ));
        };
        if !digests.matches(expected) {
            return Err(Error::integrity(
                "EXTENSION_MANIFEST_DIGEST_MISMATCH",
                format!("manifest '{key}' failed SHA-256 verification against '{expected}'"),
            ));
        }
        Ok(())
    }

    /// Verifies that a registered schema matches an expected SHA-256 digest.
    pub fn verify_schema_sha256(&self, uri: &str, expected: &str) -> Result<(), Error> {
        let base = uri.split('#').next().unwrap_or(uri);
        let Some(digests) = self.schema_digests.get(base) else {
            return Err(Error::validation(
                "EXTENSION_SCHEMA_UNRESOLVED",
                format!("schema '{uri}' is not registered in offline ExtensionRegistry"),
            ));
        };
        if !digests.matches(expected) {
            return Err(Error::integrity(
                "EXTENSION_SCHEMA_DIGEST_MISMATCH",
                format!("schema '{uri}' failed SHA-256 verification against '{expected}'"),
            ));
        }
        Ok(())
    }

    /// Builds a strictly offline [`OfflineSchemaRetriever`] for Draft 2020-12 validation.
    #[must_use]
    pub fn retriever(&self) -> OfflineSchemaRetriever {
        OfflineSchemaRetriever {
            schemas: self.schemas.clone(),
        }
    }
}
