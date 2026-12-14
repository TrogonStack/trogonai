use std::sync::OnceLock;

use buffa::MessageName;
use trogon_proto_preflight::{WireLimits, WirePreflightError, WireSchemaPool, preflight};

static CONFIGURATION_SCHEMA: OnceLock<Option<WireSchemaPool>> = OnceLock::new();

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ConfigurationWireError {
    #[error("configuration descriptor is unavailable")]
    Descriptor,
    #[error("configuration protobuf exceeds the wire limits")]
    Limits,
    #[error("configuration protobuf failed preflight: {0}")]
    Preflight(#[from] WirePreflightError),
}

pub(super) fn validate_wire<M: MessageName>(bytes: &[u8]) -> Result<(), ConfigurationWireError> {
    let schema = CONFIGURATION_SCHEMA
        .get_or_init(|| WireSchemaPool::from_descriptor_set_json(include_bytes!("configuration-descriptor.json")).ok())
        .as_ref()
        .ok_or(ConfigurationWireError::Descriptor)?;
    let descriptor = schema
        .message_by_name(M::FULL_NAME)
        .ok_or(ConfigurationWireError::Descriptor)?;
    let limits = WireLimits::new(16 * 1024 * 1024, 64, 65536).map_err(|_| ConfigurationWireError::Limits)?;
    preflight(&descriptor, bytes, limits)?;
    Ok(())
}
