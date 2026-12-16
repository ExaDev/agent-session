//! Pluggable deterministic codec hooks and `ExtensionToolMapping` adapters for `crossmap`.

use crate::convert::{serde_to_shape, shape_to_serde};
use agent_session_schema::{Error, ExtensionToolMapping, ResourceLimits, StringOrVec};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use crossmap::{CodecRegistry, ValueCodec};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;
use trilean_json_shape::Value as ShapeValue;

/// Host-supplied bidirectional value codec exposed to [`crate::DeclarativeMapper`].
pub trait CodecHook: Send + Sync + 'static {
    /// Unique codec name referenced by `op: "codec"` crosswalk rules.
    fn name(&self) -> &str;

    /// Encodes a native JSON value into its canonical IR JSON representation.
    fn encode(
        &self,
        value: &Value,
        params: Option<&Value>,
        limits: &ResourceLimits,
    ) -> Result<Value, Error>;

    /// Decodes a canonical IR JSON value back into its native JSON representation.
    fn decode(
        &self,
        value: &Value,
        params: Option<&Value>,
        limits: &ResourceLimits,
    ) -> Result<Value, Error>;
}

struct HookAdapter {
    inner: Arc<dyn CodecHook>,
    limits: ResourceLimits,
}

impl ValueCodec for HookAdapter {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn encode(
        &self,
        value: &ShapeValue,
        params: Option<&ShapeValue>,
    ) -> Result<ShapeValue, String> {
        let json_val = shape_to_serde(value, &self.limits).map_err(|e| e.to_string())?;
        let json_params = match params {
            Some(p) => Some(shape_to_serde(p, &self.limits).map_err(|e| e.to_string())?),
            None => None,
        };
        let encoded = self
            .inner
            .encode(&json_val, json_params.as_ref(), &self.limits)
            .map_err(|e| e.to_string())?;
        serde_to_shape(&encoded, &self.limits).map_err(|e| e.to_string())
    }

    fn decode(
        &self,
        value: &ShapeValue,
        params: Option<&ShapeValue>,
    ) -> Result<ShapeValue, String> {
        let json_val = shape_to_serde(value, &self.limits).map_err(|e| e.to_string())?;
        let json_params = match params {
            Some(p) => Some(shape_to_serde(p, &self.limits).map_err(|e| e.to_string())?),
            None => None,
        };
        let decoded = self
            .inner
            .decode(&json_val, json_params.as_ref(), &self.limits)
            .map_err(|e| e.to_string())?;
        serde_to_shape(&decoded, &self.limits).map_err(|e| e.to_string())
    }
}

/// Bidirectional UTF-8 string <-> standard Base64 codec (`"base64_utf8"`).
#[derive(Debug, Clone, Default)]
pub struct Base64Utf8Codec;

impl CodecHook for Base64Utf8Codec {
    fn name(&self) -> &str {
        "base64_utf8"
    }

    fn encode(
        &self,
        value: &Value,
        _params: Option<&Value>,
        _limits: &ResourceLimits,
    ) -> Result<Value, Error> {
        let text = value.as_str().ok_or_else(|| {
            Error::codec(
                "CODEC_EXPECTED_STRING",
                "base64_utf8 codec expects a string value",
            )
        })?;
        Ok(Value::String(STANDARD.encode(text.as_bytes())))
    }

    fn decode(
        &self,
        value: &Value,
        _params: Option<&Value>,
        _limits: &ResourceLimits,
    ) -> Result<Value, Error> {
        let encoded = value.as_str().ok_or_else(|| {
            Error::codec(
                "CODEC_EXPECTED_STRING",
                "base64_utf8 codec decode expects a base64 string",
            )
        })?;
        let raw = STANDARD.decode(encoded.as_bytes()).map_err(|err| {
            Error::codec(
                "CODEC_INVALID_BASE64",
                format!("invalid base64 payload: {err}"),
            )
        })?;
        let utf8 = String::from_utf8(raw).map_err(|err| {
            Error::codec(
                "CODEC_INVALID_UTF8",
                format!("decoded payload is not valid UTF-8: {err}"),
            )
        })?;
        Ok(Value::String(utf8))
    }
}

/// Validates and preserves RFC 3339 timestamp strings (`"rfc3339_normalize"`).
#[derive(Debug, Clone, Default)]
pub struct Rfc3339NormalizeCodec;

fn looks_like_rfc3339(ts: &str) -> bool {
    let bytes = ts.as_bytes();
    if bytes.len() < 20 {
        return false;
    }
    let has_date_sep =
        bytes[4] == b'-' && bytes[7] == b'-' && (bytes[10] == b'T' || bytes[10] == b't');
    let has_time_sep = bytes[13] == b':' && bytes[16] == b':';
    let has_zone = ts.ends_with('Z')
        || ts.ends_with('z')
        || ts
            .get(19..)
            .is_some_and(|tail| tail.contains('+') || tail.contains('-'));
    has_date_sep && has_time_sep && has_zone
}

impl CodecHook for Rfc3339NormalizeCodec {
    fn name(&self) -> &str {
        "rfc3339_normalize"
    }

    fn encode(
        &self,
        value: &Value,
        _params: Option<&Value>,
        _limits: &ResourceLimits,
    ) -> Result<Value, Error> {
        let ts = value.as_str().ok_or_else(|| {
            Error::codec(
                "CODEC_EXPECTED_TIMESTAMP",
                "rfc3339_normalize codec expects a timestamp string",
            )
        })?;
        if !looks_like_rfc3339(ts) {
            return Err(Error::codec(
                "CODEC_INVALID_RFC3339",
                format!("timestamp '{ts}' is not valid RFC 3339"),
            ));
        }
        Ok(Value::String(ts.to_owned()))
    }

    fn decode(
        &self,
        value: &Value,
        params: Option<&Value>,
        limits: &ResourceLimits,
    ) -> Result<Value, Error> {
        self.encode(value, params, limits)
    }
}

/// Reversible tool-alias codec (`"tool_alias:<harness_id>"`) derived from an extension's
/// [`ExtensionToolMapping`].
#[derive(Debug, Clone)]
pub struct ToolAliasCodec {
    codec_name: String,
    native_to_canonical: BTreeMap<String, String>,
    canonical_to_native: BTreeMap<String, String>,
}

impl ToolAliasCodec {
    /// Builds a codec named `tool_alias:<harness_id>` from `mapping`.
    #[must_use]
    pub fn from_mapping(harness_id: &str, mapping: &ExtensionToolMapping) -> Self {
        let mut native_to_canonical = BTreeMap::new();
        let mut canonical_to_native = BTreeMap::new();
        if let Some(n2c) = &mapping.native_to_canonical {
            for (native, canonical) in n2c {
                native_to_canonical.insert(native.clone(), canonical.as_str().to_owned());
            }
        }
        if let Some(c2n) = &mapping.canonical_to_native {
            for (canonical, target) in c2n {
                let primary = match target {
                    StringOrVec::Single(s) => Some(s.clone()),
                    StringOrVec::Many(list) => list.first().cloned(),
                };
                if let Some(primary_native) = primary {
                    canonical_to_native.insert(canonical.clone(), primary_native);
                }
            }
        }
        Self {
            codec_name: format!("tool_alias:{harness_id}"),
            native_to_canonical,
            canonical_to_native,
        }
    }
}

impl CodecHook for ToolAliasCodec {
    fn name(&self) -> &str {
        &self.codec_name
    }

    fn encode(
        &self,
        value: &Value,
        _params: Option<&Value>,
        _limits: &ResourceLimits,
    ) -> Result<Value, Error> {
        let native = value.as_str().ok_or_else(|| {
            Error::codec(
                "CODEC_EXPECTED_STRING",
                "tool_alias codec expects a tool name string",
            )
        })?;
        let mapped = self
            .native_to_canonical
            .get(native)
            .cloned()
            .unwrap_or_else(|| native.to_owned());
        Ok(Value::String(mapped))
    }

    fn decode(
        &self,
        value: &Value,
        _params: Option<&Value>,
        _limits: &ResourceLimits,
    ) -> Result<Value, Error> {
        let canonical = value.as_str().ok_or_else(|| {
            Error::codec(
                "CODEC_EXPECTED_STRING",
                "tool_alias codec decode expects a canonical tool name string",
            )
        })?;
        let mapped = self
            .canonical_to_native
            .get(canonical)
            .cloned()
            .unwrap_or_else(|| canonical.to_owned());
        Ok(Value::String(mapped))
    }
}

/// Builds a [`crossmap::CodecRegistry`] populated with built-in codecs (`base64_utf8`,
/// `rfc3339_normalize`), per-manifest `tool_alias:<harness_id>` codecs, and caller hooks.
#[must_use]
pub fn build_codec_registry(
    custom_hooks: &[Arc<dyn CodecHook>],
    tool_mappings: &[(&str, &ExtensionToolMapping)],
    limits: &ResourceLimits,
) -> CodecRegistry {
    let mut reg = CodecRegistry::new();
    reg.register(HookAdapter {
        inner: Arc::new(Base64Utf8Codec),
        limits: limits.clone(),
    });
    reg.register(HookAdapter {
        inner: Arc::new(Rfc3339NormalizeCodec),
        limits: limits.clone(),
    });
    for (harness_id, mapping) in tool_mappings {
        reg.register(HookAdapter {
            inner: Arc::new(ToolAliasCodec::from_mapping(harness_id, mapping)),
            limits: limits.clone(),
        });
    }
    for hook in custom_hooks {
        reg.register(HookAdapter {
            inner: Arc::clone(hook),
            limits: limits.clone(),
        });
    }
    reg
}
