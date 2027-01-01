use buffa::{Message, MessageName};
use trogon_proto_preflight::{WireLimits, WireMessageDescriptor, WireSchemaPool, preflight};
use trogonai_credential_broker_proto::v1alpha1::{AcquireCredentialRequest, GetCredentialAcquisitionRequest};

use super::BrokerNatsError;

pub(super) struct BrokerWire {
    pub(super) acquire: WireMessageDescriptor,
    pub(super) get: WireMessageDescriptor,
    limits: WireLimits,
}

impl BrokerWire {
    pub(super) fn new() -> Result<Self, BrokerNatsError> {
        let schema = WireSchemaPool::from_descriptor_set_json(include_bytes!("broker-descriptor.json"))?;
        let acquire = schema
            .message_by_name(AcquireCredentialRequest::FULL_NAME)
            .ok_or(BrokerNatsError::MissingRequestDescriptor)?;
        let get = schema
            .message_by_name(GetCredentialAcquisitionRequest::FULL_NAME)
            .ok_or(BrokerNatsError::MissingRequestDescriptor)?;
        Ok(Self {
            acquire,
            get,
            limits: WireLimits::new(32 * 1024, 24, 4096)?,
        })
    }

    pub(super) fn decode<T: Message>(&self, descriptor: &WireMessageDescriptor, payload: &[u8]) -> Option<T> {
        preflight(descriptor, payload, self.limits).ok()?;
        T::decode_from_slice(payload).ok()
    }
}
