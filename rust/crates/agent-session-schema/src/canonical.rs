//! Deterministic RFC 8785 (JSON Canonicalization Scheme) serializer and SHA-256 helpers.

use crate::error::Error;
use serde_json::{Number, Value};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::Write as _;

/// Compares two object keys by UTF-16 code units as required by RFC 8785 Section 3.2.3.
fn cmp_utf16(a: &str, b: &str) -> Ordering {
    let mut ita = a.encode_utf16();
    let mut itb = b.encode_utf16();
    loop {
        match (ita.next(), itb.next()) {
            (Some(ca), Some(cb)) => match ca.cmp(&cb) {
                Ordering::Equal => continue,
                non_eq => return non_eq,
            },
            (Some(_), None) => return Ordering::Greater,
            (None, Some(_)) => return Ordering::Less,
            (None, None) => return Ordering::Equal,
        }
    }
}

fn write_escaped_string(out: &mut String, s: &str) {
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{0009}' => out.push_str("\\t"),
            '\u{000A}' => out.push_str("\\n"),
            '\u{000C}' => out.push_str("\\f"),
            '\u{000D}' => out.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            other => out.push(other),
        }
    }
    out.push('"');
}

fn write_canonical_number(out: &mut String, n: &Number) -> Result<(), Error> {
    if let Some(u) = n.as_u64() {
        let _ = write!(out, "{u}");
        return Ok(());
    }
    if let Some(i) = n.as_i64() {
        let _ = write!(out, "{i}");
        return Ok(());
    }
    let Some(f) = n.as_f64() else {
        return Err(Error::validation(
            "NON_FINITE_NUMBER",
            format!("number cannot be represented as IEEE-754 finite double: {n}"),
        ));
    };
    if !f.is_finite() {
        return Err(Error::validation(
            "NON_FINITE_NUMBER",
            format!("non-finite number cannot be canonicalized: {n}"),
        ));
    }
    if f == 0.0 {
        out.push('0');
        return Ok(());
    }
    // serde_json uses zmij/ECMAScript exact round-trip double formatting when float_roundtrip is active.
    let formatted = serde_json::to_string(&Value::Number(n.clone())).map_err(|err| {
        Error::validation(
            "CANONICAL_NUMBER_ERROR",
            format!("failed formatting number {n}: {err}"),
        )
    })?;
    if formatted == "-0" || formatted == "-0.0" {
        out.push('0');
    } else if let Some(stripped) = formatted.strip_suffix(".0") {
        // Normalize integer-valued floats (e.g. `1.0` -> `1`) per RFC 8785 Section 3.2.2.3.
        if stripped.contains(['e', 'E']) {
            out.push_str(&formatted);
        } else {
            out.push_str(stripped);
        }
    } else {
        out.push_str(&formatted);
    }
    Ok(())
}

fn write_canonical_value(out: &mut String, value: &Value) -> Result<(), Error> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => write_canonical_number(out, n)?,
        Value::String(s) => write_escaped_string(out, s),
        Value::Array(items) => {
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_canonical_value(out, item)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_by(|(ka, _), (kb, _)| cmp_utf16(ka, kb));
            out.push('{');
            for (idx, (k, v)) in entries.iter().enumerate() {
                if idx > 0 {
                    out.push(',');
                }
                write_escaped_string(out, k);
                out.push(':');
                write_canonical_value(out, v)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

/// Serializes any [`serde_json::Value`] into deterministic RFC 8785 canonical JSON.
pub fn to_canonical_json(value: &Value) -> Result<String, Error> {
    let mut out = String::new();
    write_canonical_value(&mut out, value)?;
    Ok(out)
}

/// Computes the lowercase 64-hex SHA-256 digest of a byte slice.
#[must_use]
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Computes the lowercase 64-hex SHA-256 digest of a value's RFC 8785 canonical JSON form.
pub fn sha256_canonical_json(value: &Value) -> Result<String, Error> {
    let canonical = to_canonical_json(value)?;
    Ok(sha256_hex(canonical.as_bytes()))
}
