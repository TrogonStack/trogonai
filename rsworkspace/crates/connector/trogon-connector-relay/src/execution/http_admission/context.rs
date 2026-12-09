use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::{Message as _, MessageName as _};
use trogon_proto_preflight::{
    WireLimits, WireLimitsError, WireMessageDescriptor, WirePreflightError, WireSchemaError, WireSchemaPool, preflight,
};
use trogonai_proto::connections::access::v1alpha1::ProxyRequestContext;

use super::error::HttpProofError;

/// Descriptor-backed strict decoder for the exact context bytes.
///
/// A normal protobuf decoder discards unknown fields and merges duplicate
/// singular fields. Preflight rejects both before the bytes are decoded, so
/// the signature-bound context has exactly one interpretation.
pub(crate) struct ContextDecoder {
    descriptor: WireMessageDescriptor,
    limits: WireLimits,
}

impl ContextDecoder {
    pub(crate) fn new() -> Result<Self, ContextDecoderError> {
        let schema = WireSchemaPool::from_descriptor_set_json(include_bytes!("proxy-context-descriptor.json"))?;
        let descriptor = schema
            .message_by_name(ProxyRequestContext::FULL_NAME)
            .ok_or(ContextDecoderError::MissingDescriptor)?;
        let limits = WireLimits::new(MAX_CONTEXT_BYTES, MAX_CONTEXT_DEPTH, MAX_CONTEXT_FIELDS)?;
        Ok(Self { descriptor, limits })
    }

    pub(crate) fn decode_header(&self, value: &str) -> Result<ProxyRequestContext, HttpProofError> {
        let bytes = URL_SAFE_NO_PAD
            .decode(value)
            .map_err(|_| HttpProofError::ContextFormat)?;
        if URL_SAFE_NO_PAD.encode(&bytes) != value {
            return Err(HttpProofError::ContextFormat);
        }
        if bytes.len() > MAX_CONTEXT_BYTES {
            return Err(HttpProofError::ContextTooLarge);
        }
        preflight(&self.descriptor, &bytes, self.limits).map_err(map_preflight)?;
        let context = ProxyRequestContext::decode_from_slice(&bytes).map_err(|_| HttpProofError::ContextFormat)?;
        require_context_shape(&context)?;
        Ok(context)
    }
}

fn require_context_shape(context: &ProxyRequestContext) -> Result<(), HttpProofError> {
    let binding = context
        .binding_ref
        .as_option()
        .ok_or(HttpProofError::ContextMissingField)?;
    let binding_id = binding
        .binding_id
        .as_option()
        .ok_or(HttpProofError::ContextMissingField)?;
    let grant = binding
        .grant_ref
        .as_option()
        .ok_or(HttpProofError::ContextMissingField)?;
    let grant_id = grant.grant_id.as_option().ok_or(HttpProofError::ContextMissingField)?;
    let parent = grant
        .resource_parent
        .as_option()
        .ok_or(HttpProofError::ContextMissingField)?;
    let project = parent
        .project_id
        .as_option()
        .ok_or(HttpProofError::ContextMissingField)?;
    let invocation = context
        .invocation_id
        .as_option()
        .ok_or(HttpProofError::ContextMissingField)?;
    for value in [&binding_id.value, &grant_id.value, &project.value, &invocation.value] {
        if value.is_empty() {
            return Err(HttpProofError::ContextString);
        }
    }
    Ok(())
}

fn map_preflight(error: WirePreflightError) -> HttpProofError {
    match error {
        WirePreflightError::TooLarge => HttpProofError::ContextTooLarge,
        WirePreflightError::UnknownField { .. } => HttpProofError::ContextUnknownField,
        WirePreflightError::DuplicateSingular { .. } => HttpProofError::ContextDuplicateField,
        WirePreflightError::WrongWireType { .. } => HttpProofError::ContextWireType,
        WirePreflightError::Truncated => HttpProofError::ContextTruncated,
        WirePreflightError::MissingRequired { .. } => HttpProofError::ContextMissingField,
        WirePreflightError::InvalidUtf8 { .. } => HttpProofError::ContextString,
        _ => HttpProofError::ContextFormat,
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ContextDecoderError {
    #[error("embedded proxy context descriptor is invalid")]
    Schema(#[from] WireSchemaError),
    #[error("embedded proxy context descriptor has no ProxyRequestContext")]
    MissingDescriptor,
    #[error("proxy context wire limits are invalid")]
    Limits(#[from] WireLimitsError),
}

mod constants;
pub(crate) use constants::MAX_CONTEXT_BYTES;
use constants::MAX_CONTEXT_DEPTH;
use constants::MAX_CONTEXT_FIELDS;
