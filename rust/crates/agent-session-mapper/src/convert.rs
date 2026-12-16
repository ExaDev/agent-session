//! Resource-bounded lossless conversions between `serde_json::Value` and `trilean_json_shape::Value`.

use agent_session_schema::{Error, ResourceLimits, check_json_limits};
use serde_json::Value;
use trilean_json_shape::Value as ShapeValue;

fn validate_shape_limits(
    node: &ShapeValue,
    depth: usize,
    limits: &ResourceLimits,
) -> Result<(), Error> {
    if depth > limits.max_nesting_depth {
        return Err(Error::resource_limit(
            "MAX_NESTING_DEPTH_EXCEEDED",
            format!(
                "JSON nesting depth {depth} exceeds maximum {}",
                limits.max_nesting_depth
            ),
        ));
    }
    match node {
        ShapeValue::Array(items) => {
            if items.len() > limits.max_array_length {
                return Err(Error::resource_limit(
                    "MAX_ARRAY_LENGTH_EXCEEDED",
                    format!(
                        "JSON array length {} exceeds maximum {}",
                        items.len(),
                        limits.max_array_length
                    ),
                ));
            }
            for item in items {
                validate_shape_limits(item, depth + 1, limits)?;
            }
        }
        ShapeValue::Object(entries) => {
            for (_, v) in entries {
                validate_shape_limits(v, depth + 1, limits)?;
            }
        }
        ShapeValue::Null | ShapeValue::Bool(_) | ShapeValue::Number(_) | ShapeValue::String(_) => {}
    }
    Ok(())
}

/// Converts a `serde_json::Value` into a `trilean_json_shape::Value` after enforcing [`ResourceLimits`].
pub fn serde_to_shape(val: &Value, limits: &ResourceLimits) -> Result<ShapeValue, Error> {
    check_json_limits(val, limits)?;
    serde_to_shape_inner(val)
}

fn serde_to_shape_inner(val: &Value) -> Result<ShapeValue, Error> {
    match val {
        Value::Null => Ok(ShapeValue::Null),
        Value::Bool(b) => Ok(ShapeValue::Bool(*b)),
        Value::Number(n) => {
            let f = n.as_f64().filter(|x| x.is_finite()).ok_or_else(|| {
                Error::validation("NON_FINITE_NUMBER", format!("non-finite JSON number '{n}'"))
            })?;
            Ok(ShapeValue::Number(f))
        }
        Value::String(s) => Ok(ShapeValue::String(s.clone())),
        Value::Array(items) => {
            let mut out = Vec::with_capacity(items.len());
            for item in items {
                out.push(serde_to_shape_inner(item)?);
            }
            Ok(ShapeValue::Array(out))
        }
        Value::Object(map) => {
            let mut pairs = Vec::with_capacity(map.len());
            for (k, v) in map {
                pairs.push((k.clone(), serde_to_shape_inner(v)?));
            }
            Ok(ShapeValue::Object(pairs))
        }
    }
}

/// Converts a `trilean_json_shape::Value` back into a `serde_json::Value` preserving ECMAScript
/// number representation parity and enforcing [`ResourceLimits`].
pub fn shape_to_serde(val: &ShapeValue, limits: &ResourceLimits) -> Result<Value, Error> {
    validate_shape_limits(val, 1, limits)?;
    let serialized = crossmap::stringify(val);
    let parsed: Value = serde_json::from_str(&serialized).map_err(|err| {
        Error::codec(
            "SHAPE_SERIALIZE_ERROR",
            format!("failed converting trilean_json_shape value to serde_json: {err}"),
        )
    })?;
    check_json_limits(&parsed, limits)?;
    Ok(parsed)
}
