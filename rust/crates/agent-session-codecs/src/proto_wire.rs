//! Pure-Rust, `wasm32`-clean Protobuf wire-level AST codec (`#![forbid(unsafe_code)]`).
//!
//! Preserves exact field ordering, unknown fields, non-minimal varints, and explicit Proto3
//! zero-default values bit-for-bit (`encode(decode(bytes)) == bytes`) under [`ResourceLimits`].

use agent_session_schema::{Error, ResourceLimits};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

const MAX_VARINT_BYTES: usize = 10;

/// Raw Protobuf wire-level field value preserving explicit Proto3 defaults and unknown fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "wire_type", rename_all = "snake_case")]
pub enum WireValue {
    /// Wire type `0` (varint): decoded unsigned integer paired with its exact encoded LEB128 bytes.
    Varint {
        /// Decoded unsigned 64-bit value.
        value: u64,
        /// Exact wire-encoded LEB128 byte sequence (e.g. `[0x00]` for explicit zero defaults).
        raw: Vec<u8>,
    },
    /// Wire type `1` (64-bit little-endian fixed value).
    Fixed64([u8; 8]),
    /// Wire type `2` (length-delimited payload bytes for strings, bytes, packed fields, or messages).
    LengthDelimited(Vec<u8>),
    /// Wire type `5` (32-bit little-endian fixed value).
    Fixed32([u8; 4]),
}

/// A single decoded or synthesized Protobuf wire field in stream order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtoField {
    /// Positive Protobuf field number (`1..=536_870_911`).
    pub field_number: u32,
    /// Wire-level value preserving explicit defaults and unknown tags.
    pub wire_value: WireValue,
}

/// Ordered wire-level Protobuf message AST guaranteeing lossless round-trip serialization.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ProtoMessage {
    /// Ordered list of wire fields as encoded on the wire.
    #[serde(default)]
    pub fields: Vec<ProtoField>,
}

fn decode_varint(bytes: &[u8], pos: &mut usize) -> Result<(u64, Vec<u8>), Error> {
    let start = *pos;
    let mut value = 0u64;
    let mut shift = 0u32;

    for idx in 0..MAX_VARINT_BYTES {
        let Some(&b) = bytes.get(*pos) else {
            return Err(Error::codec(
                "PROTOBUF_TRUNCATED_VARINT",
                format!("unexpected EOF reading varint at byte offset {start}"),
            ));
        };
        *pos += 1;

        if idx == MAX_VARINT_BYTES - 1 && b > 0x01 {
            return Err(Error::codec(
                "PROTOBUF_VARINT_OVERFLOW",
                format!("10th varint byte overflows u64 at offset {start}"),
            ));
        }
        value |= u64::from(b & 0x7f) << shift;
        if (b & 0x80) == 0 {
            return Ok((value, bytes[start..*pos].to_vec()));
        }
        shift += 7;
    }

    Err(Error::codec(
        "PROTOBUF_VARINT_OVERFLOW",
        format!("varint exceeded {MAX_VARINT_BYTES} bytes at offset {start}"),
    ))
}

fn encode_varint(mut value: u64, out: &mut Vec<u8>) {
    loop {
        let low = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            out.push(low);
            break;
        }
        out.push(low | 0x80);
    }
}

impl ProtoMessage {
    /// Decodes raw Protobuf wire bytes into a lossless [`ProtoMessage`] AST under `limits`.
    pub fn decode(bytes: &[u8], limits: &ResourceLimits) -> Result<Self, Error> {
        Self::decode_at_depth(bytes, 0, limits)
    }

    /// Decodes raw Protobuf wire bytes at explicit nesting `depth`, enforcing `max_nesting_depth`.
    pub fn decode_at_depth(
        bytes: &[u8],
        depth: usize,
        limits: &ResourceLimits,
    ) -> Result<Self, Error> {
        if depth > limits.max_nesting_depth {
            return Err(Error::resource_limit(
                "MAX_NESTING_DEPTH_EXCEEDED",
                format!(
                    "protobuf nesting depth {depth} exceeds limit {}",
                    limits.max_nesting_depth
                ),
            ));
        }
        if bytes.len() > limits.max_frame_bytes {
            return Err(Error::resource_limit(
                "MAX_FRAME_BYTES_EXCEEDED",
                format!(
                    "protobuf payload ({} bytes) exceeds max_frame_bytes ({})",
                    bytes.len(),
                    limits.max_frame_bytes
                ),
            ));
        }

        let mut fields = Vec::new();
        let mut pos = 0usize;
        while pos < bytes.len() {
            if fields.len() >= limits.max_array_length {
                return Err(Error::resource_limit(
                    "MAX_ARRAY_LENGTH_EXCEEDED",
                    format!(
                        "protobuf field count exceeds max_array_length ({})",
                        limits.max_array_length
                    ),
                ));
            }
            let tag_offset = pos;
            let (tag, _raw_tag) = decode_varint(bytes, &mut pos)?;
            let wire_type = (tag & 0x07) as u8;
            let field_num_u64 = tag >> 3;
            let field_number = u32::try_from(field_num_u64)
                .ok()
                .filter(|&n| n > 0)
                .ok_or_else(|| {
                    Error::codec(
                        "PROTOBUF_INVALID_FIELD_NUMBER",
                        format!(
                            "invalid protobuf field number {field_num_u64} at offset {tag_offset}"
                        ),
                    )
                })?;

            let wire_value = match wire_type {
                0 => {
                    let (value, raw) = decode_varint(bytes, &mut pos)?;
                    WireValue::Varint { value, raw }
                }
                1 => {
                    let end = pos.checked_add(8).ok_or_else(|| {
                        Error::codec("PROTOBUF_OFFSET_OVERFLOW", "fixed64 offset overflow")
                    })?;
                    let slice = bytes.get(pos..end).ok_or_else(|| {
                        Error::codec(
                            "PROTOBUF_TRUNCATED_FIXED64",
                            format!("truncated fixed64 at byte offset {pos}"),
                        )
                    })?;
                    pos = end;
                    let mut buf = [0u8; 8];
                    buf.copy_from_slice(slice);
                    WireValue::Fixed64(buf)
                }
                2 => {
                    let (len_u64, _raw_len) = decode_varint(bytes, &mut pos)?;
                    let len = usize::try_from(len_u64).map_err(|_| {
                        Error::codec("PROTOBUF_LENGTH_OVERFLOW", "length-delimited size overflow")
                    })?;
                    if len > limits.max_frame_bytes {
                        return Err(Error::resource_limit(
                            "MAX_FRAME_BYTES_EXCEEDED",
                            format!(
                                "protobuf length-delimited field ({len} bytes) exceeds max_frame_bytes ({})",
                                limits.max_frame_bytes
                            ),
                        ));
                    }
                    let end = pos.checked_add(len).ok_or_else(|| {
                        Error::codec("PROTOBUF_OFFSET_OVERFLOW", "length-delimited end overflow")
                    })?;
                    let slice = bytes.get(pos..end).ok_or_else(|| {
                        Error::codec(
                            "PROTOBUF_TRUNCATED_BYTES",
                            format!(
                                "truncated length-delimited field (needed {len} bytes at offset {pos})"
                            ),
                        )
                    })?;
                    pos = end;
                    WireValue::LengthDelimited(slice.to_vec())
                }
                5 => {
                    let end = pos.checked_add(4).ok_or_else(|| {
                        Error::codec("PROTOBUF_OFFSET_OVERFLOW", "fixed32 offset overflow")
                    })?;
                    let slice = bytes.get(pos..end).ok_or_else(|| {
                        Error::codec(
                            "PROTOBUF_TRUNCATED_FIXED32",
                            format!("truncated fixed32 at byte offset {pos}"),
                        )
                    })?;
                    pos = end;
                    let mut buf = [0u8; 4];
                    buf.copy_from_slice(slice);
                    WireValue::Fixed32(buf)
                }
                other => {
                    return Err(Error::codec(
                        "PROTOBUF_UNSUPPORTED_WIRE_TYPE",
                        format!("unsupported protobuf wire type {other} at offset {tag_offset}"),
                    ));
                }
            };

            fields.push(ProtoField {
                field_number,
                wire_value,
            });
        }

        Ok(Self { fields })
    }

    /// Decodes a Base64-encoded wire payload using standard Base64 and validates via [`ProtoMessage::decode`].
    pub fn decode_base64(encoded: &str, limits: &ResourceLimits) -> Result<Self, Error> {
        let bytes = STANDARD.decode(encoded).map_err(|err| {
            Error::codec(
                "PROTOBUF_BASE64_DECODE_ERROR",
                format!("invalid base64 protobuf payload: {err}"),
            )
        })?;
        Self::decode(&bytes, limits)
    }

    /// Re-encodes this [`ProtoMessage`] back to Protobuf wire bytes preserving field order,
    /// unknown fields, and explicit Proto3 zero-default wire values verbatim.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for field in &self.fields {
            let wire_type = match &field.wire_value {
                WireValue::Varint { .. } => 0u64,
                WireValue::Fixed64(_) => 1u64,
                WireValue::LengthDelimited(_) => 2u64,
                WireValue::Fixed32(_) => 5u64,
            };
            let tag = (u64::from(field.field_number) << 3) | wire_type;
            encode_varint(tag, &mut out);

            match &field.wire_value {
                WireValue::Varint { value, raw } => {
                    if raw.is_empty() {
                        encode_varint(*value, &mut out);
                    } else {
                        out.extend_from_slice(raw);
                    }
                }
                WireValue::Fixed64(buf) => out.extend_from_slice(buf),
                WireValue::LengthDelimited(data) => {
                    encode_varint(u64::try_from(data.len()).unwrap_or(u64::MAX), &mut out);
                    out.extend_from_slice(data);
                }
                WireValue::Fixed32(buf) => out.extend_from_slice(buf),
            }
        }
        out
    }

    /// Encodes this [`ProtoMessage`] as standard Base64.
    #[must_use]
    pub fn encode_base64(&self) -> String {
        STANDARD.encode(self.encode())
    }

    /// Decodes the first length-delimited occurrence of `field_number` as a nested [`ProtoMessage`],
    /// incrementing nesting depth cleanly against `limits.max_nesting_depth`.
    pub fn decode_nested_field(
        &self,
        field_number: u32,
        current_depth: usize,
        limits: &ResourceLimits,
    ) -> Result<Option<Self>, Error> {
        for field in &self.fields {
            if field.field_number == field_number
                && let WireValue::LengthDelimited(data) = &field.wire_value
            {
                return Self::decode_at_depth(data, current_depth + 1, limits).map(Some);
            }
        }
        Ok(None)
    }

    /// Returns the first UTF-8 string value stored under `field_number`.
    #[must_use]
    pub fn first_string(&self, field_number: u32) -> Option<String> {
        self.fields.iter().find_map(|f| {
            if f.field_number == field_number
                && let WireValue::LengthDelimited(data) = &f.wire_value
            {
                std::str::from_utf8(data).ok().map(str::to_owned)
            } else {
                None
            }
        })
    }

    /// Returns the first varint value stored under `field_number`.
    #[must_use]
    pub fn first_varint(&self, field_number: u32) -> Option<u64> {
        self.fields.iter().find_map(|f| {
            if f.field_number == field_number
                && let WireValue::Varint { value, .. } = f.wire_value
            {
                Some(value)
            } else {
                None
            }
        })
    }

    /// Returns all length-delimited byte slices for `field_number` in wire order.
    #[must_use]
    pub fn all_bytes(&self, field_number: u32) -> Vec<&[u8]> {
        self.fields
            .iter()
            .filter_map(|f| {
                if f.field_number == field_number
                    && let WireValue::LengthDelimited(data) = &f.wire_value
                {
                    Some(data.as_slice())
                } else {
                    None
                }
            })
            .collect()
    }

    /// Appends a varint field (preserving explicit zero defaults cleanly via non-empty raw bytes).
    pub fn push_varint(&mut self, field_number: u32, value: u64) {
        let mut raw = Vec::new();
        encode_varint(value, &mut raw);
        self.fields.push(ProtoField {
            field_number,
            wire_value: WireValue::Varint { value, raw },
        });
    }

    /// Appends a UTF-8 length-delimited string field (even when empty).
    pub fn push_string(&mut self, field_number: u32, value: &str) {
        self.fields.push(ProtoField {
            field_number,
            wire_value: WireValue::LengthDelimited(value.as_bytes().to_vec()),
        });
    }

    /// Appends a raw length-delimited byte field.
    pub fn push_bytes(&mut self, field_number: u32, bytes: Vec<u8>) {
        self.fields.push(ProtoField {
            field_number,
            wire_value: WireValue::LengthDelimited(bytes),
        });
    }
}
