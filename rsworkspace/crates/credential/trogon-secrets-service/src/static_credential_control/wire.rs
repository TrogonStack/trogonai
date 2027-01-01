use buffa::{Message, MessageName as _};
use trogon_proto_preflight::{WireLimits, WireMessageDescriptor, WireSchemaPool, preflight};
use trogonai_credential_broker_proto::material::v1alpha1::{
    ProvisionStaticConnectionRequest, ReplaceStaticCredentialRequest, StaticCredentialSubmission,
};

use super::StaticControlError;

pub struct StaticControlWire {
    provision: WireMessageDescriptor,
    replace: WireMessageDescriptor,
    submission: WireMessageDescriptor,
    request_limits: WireLimits,
    submission_limits: WireLimits,
}

impl StaticControlWire {
    pub fn new() -> Result<Self, StaticControlWireError> {
        let schema = WireSchemaPool::from_descriptor_set_json(include_bytes!("static-control-descriptor.json"))?;
        let provision = schema
            .message_by_name(ProvisionStaticConnectionRequest::FULL_NAME)
            .ok_or(StaticControlWireError::MissingRequestDescriptor)?;
        let replace = schema
            .message_by_name(ReplaceStaticCredentialRequest::FULL_NAME)
            .ok_or(StaticControlWireError::MissingRequestDescriptor)?;
        let submission = schema
            .message_by_name(StaticCredentialSubmission::FULL_NAME)
            .ok_or(StaticControlWireError::MissingSubmissionDescriptor)?;
        Ok(Self {
            provision,
            replace,
            submission,
            request_limits: WireLimits::new(MAX_REQUEST_BYTES, WIRE_DEPTH, WIRE_FIELDS)?,
            submission_limits: WireLimits::new(MAX_SEALED_SUBMISSION_BYTES, WIRE_DEPTH, WIRE_FIELDS)?,
        })
    }

    pub fn decode_provision(&self, payload: &[u8]) -> Result<ProvisionStaticConnectionRequest, StaticControlError> {
        self.decode(&self.provision, payload, self.request_limits)
    }

    pub fn decode_replace(&self, payload: &[u8]) -> Result<ReplaceStaticCredentialRequest, StaticControlError> {
        self.decode(&self.replace, payload, self.request_limits)
    }

    pub fn decode_submission(&self, plaintext: &[u8]) -> Result<StaticCredentialSubmission, StaticControlError> {
        self.decode(&self.submission, plaintext, self.submission_limits)
    }

    fn decode<T: Message>(
        &self,
        descriptor: &WireMessageDescriptor,
        payload: &[u8],
        limits: WireLimits,
    ) -> Result<T, StaticControlError> {
        preflight(descriptor, payload, limits).map_err(|_| StaticControlError::Malformed)?;
        T::decode_from_slice(payload).map_err(|_| StaticControlError::Malformed)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum StaticControlWireError {
    #[error("invalid static credential control wire descriptor")]
    Schema(#[from] trogon_proto_preflight::WireSchemaError),
    #[error("invalid static credential control wire limits")]
    Limits(#[from] trogon_proto_preflight::WireLimitsError),
    #[error("static credential control request descriptor is missing")]
    MissingRequestDescriptor,
    #[error("static credential submission descriptor is missing")]
    MissingSubmissionDescriptor,
}

mod constants;
pub use constants::MAX_INTENT_BYTES;
pub use constants::MAX_REQUEST_BYTES;
pub use constants::MAX_SEALED_SUBMISSION_BYTES;
use constants::WIRE_DEPTH;
use constants::WIRE_FIELDS;
