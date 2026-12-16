//! Lossless `agent-session.envelope.v1` tunnel packing and unpacking with SHA-256 verification.

use agent_session_schema::{
    AgentSession, Error, ResourceLimits, TunnelDocumentPayload, TunnelEncoding, TunnelEnvelope,
    check_json_limits, sha256_canonical_json,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde_json::Value;
use std::io::{Read, Write};

/// Packs a canonical [`AgentSession`] document into a [`TunnelEnvelope`] (`agent-session.envelope.v1`)
/// with a lowercase 64-hex RFC 8785 canonical SHA-256 checksum.
pub fn pack_tunnel_envelope(
    session: &AgentSession,
    encoding: TunnelEncoding,
    created_at: Option<String>,
) -> Result<TunnelEnvelope, Error> {
    let value = serde_json::to_value(session).map_err(|err| {
        Error::codec(
            "TUNNEL_SERIALIZE_ERROR",
            format!("failed serializing session for tunnel: {err}"),
        )
    })?;
    let checksum = sha256_canonical_json(&value)?;

    let payload = match encoding {
        TunnelEncoding::Json => TunnelDocumentPayload::Document(Box::new(session.clone())),
        TunnelEncoding::GzipBase64 => {
            let json_bytes = serde_json::to_vec(&value).map_err(|err| {
                Error::codec(
                    "TUNNEL_JSON_ERROR",
                    format!("failed encoding session bytes: {err}"),
                )
            })?;
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&json_bytes).map_err(|err| {
                Error::codec("TUNNEL_COMPRESS_ERROR", format!("gzip write failed: {err}"))
            })?;
            let compressed = encoder.finish().map_err(|err| {
                Error::codec(
                    "TUNNEL_COMPRESS_ERROR",
                    format!("gzip finish failed: {err}"),
                )
            })?;
            TunnelDocumentPayload::Encoded(STANDARD.encode(compressed))
        }
        _ => {
            return Err(Error::codec(
                "UNSUPPORTED_TUNNEL_ENCODING",
                "unsupported TunnelEncoding variant",
            ));
        }
    };

    Ok(TunnelEnvelope {
        envelope_version: agent_session_schema::SPEC_VERSION.to_owned(),
        source_harness: session.session.origin.harness.clone(),
        encoding,
        document: Some(payload),
        entry_origins: None,
        checksum_sha256: Some(checksum),
        created_at,
    })
}

/// Unpacks and cryptographically verifies a [`TunnelEnvelope`], enforcing
/// [`ResourceLimits::max_decompressed_bytes`] and [`IntegrityMismatchError`](agent_session_schema::ErrorKind::IntegrityMismatchError) on checksum tamper.
pub fn unpack_tunnel_envelope(
    envelope: &TunnelEnvelope,
    limits: &ResourceLimits,
) -> Result<AgentSession, Error> {
    if envelope.envelope_version != agent_session_schema::SPEC_VERSION {
        return Err(Error::validation(
            "UNSUPPORTED_TUNNEL_VERSION",
            format!(
                "unsupported TunnelEnvelope version '{}'",
                envelope.envelope_version
            ),
        ));
    }

    let doc_payload = envelope.document.as_ref().ok_or_else(|| {
        Error::validation(
            "TUNNEL_MISSING_DOCUMENT",
            "TunnelEnvelope has neither full document payload nor unpackable snapshot",
        )
    })?;

    let value: Value = match (envelope.encoding, doc_payload) {
        (TunnelEncoding::Json, TunnelDocumentPayload::Document(session)) => {
            serde_json::to_value(session).map_err(|err| {
                Error::codec(
                    "TUNNEL_JSON_ERROR",
                    format!("failed re-encoding tunnel doc: {err}"),
                )
            })?
        }
        (TunnelEncoding::GzipBase64, TunnelDocumentPayload::Encoded(b64)) => {
            let compressed = STANDARD.decode(b64.trim()).map_err(|err| {
                Error::codec(
                    "TUNNEL_BASE64_ERROR",
                    format!("invalid tunnel base64: {err}"),
                )
            })?;
            let decoder = GzDecoder::new(compressed.as_slice());
            let max_bytes = limits.max_decompressed_bytes;
            let mut bounded = decoder.take((max_bytes as u64).saturating_add(1));
            let mut decompressed = Vec::new();
            bounded.read_to_end(&mut decompressed).map_err(|err| {
                Error::codec(
                    "TUNNEL_DECOMPRESS_ERROR",
                    format!("gzip decompression failed: {err}"),
                )
            })?;
            if decompressed.len() > max_bytes {
                return Err(Error::resource_limit(
                    "MAX_DECOMPRESSED_BYTES_EXCEEDED",
                    format!("decompressed tunnel payload exceeds limit of {max_bytes} bytes"),
                ));
            }
            serde_json::from_slice(&decompressed).map_err(|err| {
                Error::codec(
                    "TUNNEL_INVALID_JSON",
                    format!("decompressed tunnel JSON invalid: {err}"),
                )
            })?
        }
        _ => {
            return Err(Error::validation(
                "TUNNEL_ENCODING_MISMATCH",
                "TunnelEnvelope encoding does not match embedded document representation",
            ));
        }
    };

    check_json_limits(&value, limits)?;

    if let Some(expected_sha) = &envelope.checksum_sha256 {
        let actual_sha = sha256_canonical_json(&value)?;
        if actual_sha != expected_sha.to_ascii_lowercase() {
            return Err(Error::integrity(
                "TUNNEL_CHECKSUM_MISMATCH",
                format!(
                    "TunnelEnvelope SHA-256 mismatch: expected {expected_sha}, computed {actual_sha}"
                ),
            ));
        }
    }

    serde_json::from_value(value).map_err(|err| {
        Error::validation(
            "TUNNEL_INVALID_SESSION",
            format!("unpacked tunnel document invalid: {err}"),
        )
    })
}
