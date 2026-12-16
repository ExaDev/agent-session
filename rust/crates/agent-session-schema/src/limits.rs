//! Resource bounds and structural JSON traversal limits.

use crate::error::Error;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Default maximum JSON container nesting depth (`500`).
pub const DEFAULT_MAX_NESTING_DEPTH: usize = 500;
/// Default maximum JSON array length (`65_536`).
pub const DEFAULT_MAX_ARRAY_LENGTH: usize = 65_536;
/// Default maximum single JSONL stream frame byte size (`16 MiB`).
pub const DEFAULT_MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
/// Default maximum decompressed archive/tunnel payload byte size (`64 MiB`).
pub const DEFAULT_MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024;

/// Configurable resource and decompression bounds protecting native and WASM hosts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct ResourceLimits {
    /// Maximum allowed JSON object/array nesting depth.
    pub max_nesting_depth: usize,
    /// Maximum allowed elements inside any JSON array.
    pub max_array_length: usize,
    /// Maximum byte length allowed for a single JSONL stream frame line.
    pub max_frame_bytes: usize,
    /// Maximum byte size allowed when inflating compressed payloads or `.jsonl.zst` files.
    pub max_decompressed_bytes: usize,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            max_nesting_depth: DEFAULT_MAX_NESTING_DEPTH,
            max_array_length: DEFAULT_MAX_ARRAY_LENGTH,
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            max_decompressed_bytes: DEFAULT_MAX_DECOMPRESSED_BYTES,
        }
    }
}

impl ResourceLimits {
    /// Creates [`ResourceLimits`] initialized to canonical safe defaults.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

fn escape_pointer_segment(segment: &str) -> String {
    if !segment.contains('~') && !segment.contains('/') {
        return segment.to_owned();
    }
    let mut out = String::with_capacity(segment.len() + 2);
    for ch in segment.chars() {
        match ch {
            '~' => out.push_str("~0"),
            '/' => out.push_str("~1"),
            other => out.push(other),
        }
    }
    out
}

/// Validates that a JSON value stays within [`ResourceLimits`] using an explicit
/// iterative stack so adversarial recursion never overflows the Rust call stack.
pub fn check_json_limits(value: &Value, limits: &ResourceLimits) -> Result<(), Error> {
    let mut stack: Vec<(&Value, usize, String)> = Vec::new();
    stack.push((value, 1, String::new()));

    while let Some((node, depth, path)) = stack.pop() {
        if depth > limits.max_nesting_depth {
            let display_path = if path.is_empty() {
                "/".to_owned()
            } else {
                path
            };
            return Err(Error::resource_limit(
                "MAX_NESTING_DEPTH_EXCEEDED",
                format!(
                    "JSON nesting depth {depth} exceeds limit of {}",
                    limits.max_nesting_depth
                ),
            )
            .with_path(display_path));
        }
        match node {
            Value::Array(items) => {
                if items.len() > limits.max_array_length {
                    let display_path = if path.is_empty() {
                        "/".to_owned()
                    } else {
                        path
                    };
                    return Err(Error::resource_limit(
                        "MAX_ARRAY_LENGTH_EXCEEDED",
                        format!(
                            "JSON array length {} exceeds limit of {}",
                            items.len(),
                            limits.max_array_length
                        ),
                    )
                    .with_path(display_path));
                }
                for (idx, item) in items.iter().enumerate() {
                    let next_depth = depth + 1;
                    let child_path = format!("{path}/{idx}");
                    stack.push((item, next_depth, child_path));
                }
            }
            Value::Object(map) => {
                for (key, val) in map {
                    let next_depth = depth + 1;
                    let escaped = escape_pointer_segment(key);
                    let child_path = format!("{path}/{escaped}");
                    stack.push((val, next_depth, child_path));
                }
            }
            Value::Null | Value::Bool(_) | Value::Number(_) | Value::String(_) => {}
        }
    }

    Ok(())
}
