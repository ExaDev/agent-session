//! Declarative `x-*` / reverse-DNS extension record encoding/decoding and `required: true` checks.

use agent_session_mapper::{DeclarativeMapper, enforce_required_extensions};
use agent_session_schema::{AgentSession, DeclarativeMappingScope, Error, ExtensionRegistry};
use serde_json::Value;

/// Decodes a native extension record into canonical IR JSON using `mapper`'s offline
/// `HarnessExtensionManifest` crosswalk for `(harness_id, scope)`.
pub fn decode_extension_record(
    mapper: &DeclarativeMapper,
    harness_id: &str,
    scope: DeclarativeMappingScope,
    native_record: &Value,
) -> Result<Value, Error> {
    mapper.map_native_to_ir(harness_id, scope, native_record)
}

/// Encodes a canonical IR JSON record back into extension-native shape using `mapper`.
pub fn encode_extension_record(
    mapper: &DeclarativeMapper,
    harness_id: &str,
    scope: DeclarativeMappingScope,
    ir_record: &Value,
) -> Result<Value, Error> {
    mapper.map_ir_to_native(harness_id, scope, ir_record)
}

/// Validates that all `required: true` extensions declared on `session` are known to either
/// `mapper` or `schema_registry`, failing with `RequiredExtensionRefusal` otherwise.
pub fn verify_session_extension_requirements(
    session: &AgentSession,
    mapper: &DeclarativeMapper,
    schema_registry: Option<&ExtensionRegistry>,
    allow_lossy_override: bool,
) -> Result<Vec<String>, Error> {
    enforce_required_extensions(session, mapper, schema_registry, allow_lossy_override)
}
