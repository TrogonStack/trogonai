use buffa::{Message as _, MessageName as _};
use trogon_proto_preflight::{WireLimits, WireLimitsError, WireMessageDescriptor, WireSchemaPool, preflight};
use trogonai_proto::secrets::exchange::v1alpha1::ResolveForTrustedUseRequest;

use super::MAX_STAGED_PROBE_REQUEST_BYTES;

const MAX_WIRE_DEPTH: usize = 32;
const MAX_WIRE_FIELDS: usize = 4096;

/// Strict protobuf decoding for the resolve request.
///
/// Preflight runs before the ordinary decoder can discard unknown fields or
/// merge duplicates. Regenerate `resolve-descriptor.json` with:
///
/// ```text
/// buf build proto --as-file-descriptor-set --exclude-source-info \
///   --path proto/trogonai/secrets/exchange/v1alpha1/resolve.proto \
///   -o rsworkspace/crates/credential/trogon-secrets-service/src/staged_probe_access/resolve-descriptor.json
/// ```
#[derive(Clone, Debug)]
pub struct StagedProbeWire {
    request: WireMessageDescriptor,
    limits: WireLimits,
}

impl StagedProbeWire {
    pub fn new() -> Result<Self, StagedProbeWireError> {
        let schema = WireSchemaPool::from_descriptor_set_json(include_bytes!("resolve-descriptor.json"))?;
        let request = schema
            .message_by_name(ResolveForTrustedUseRequest::FULL_NAME)
            .ok_or(StagedProbeWireError::MissingDescriptor)?;
        let limits = WireLimits::new(MAX_STAGED_PROBE_REQUEST_BYTES, MAX_WIRE_DEPTH, MAX_WIRE_FIELDS)?;
        Ok(Self { request, limits })
    }

    pub fn decode_request(&self, bytes: &[u8]) -> Result<ResolveForTrustedUseRequest, StagedProbeWireError> {
        preflight(&self.request, bytes, self.limits)?;
        ResolveForTrustedUseRequest::decode_from_slice(bytes).map_err(|_| StagedProbeWireError::Decode)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StagedProbeWireError {
    #[error("staged probe wire descriptor is invalid: {0}")]
    Schema(#[from] trogon_proto_preflight::WireSchemaError),
    #[error("staged probe wire limits are invalid: {0}")]
    Limits(#[from] WireLimitsError),
    #[error("staged probe wire descriptor is missing the resolve request")]
    MissingDescriptor,
    #[error("staged probe protobuf failed strict preflight: {0}")]
    Preflight(#[from] trogon_proto_preflight::WirePreflightError),
    #[error("staged probe protobuf could not be decoded")]
    Decode,
}
