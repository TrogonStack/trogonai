use buffa::MessageName as _;
use trogon_proto_preflight::{WireLimits, WireLimitsError, WireMessageDescriptor, WireSchemaPool, preflight};
use trogonai_proto::secrets::exchange::v1alpha1::{
    AccountIdentityProbe, FingerprintAccountIdentityRequest, GetAccountIdentityReceiptRequest,
};

pub(crate) const MAX_IDENTITY_WIRE_BYTES: usize = 16 * 1024;
const MAX_WIRE_DEPTH: usize = 32;
const MAX_WIRE_FIELDS: usize = 4096;

/// Strict protobuf decoding for the sealed request and probe. Preflight runs
/// before the ordinary decoder can discard unknown fields or merge duplicates.
#[derive(Clone, Debug)]
pub struct AccountIdentityWire {
    fingerprint_request: WireMessageDescriptor,
    get_request: WireMessageDescriptor,
    probe: WireMessageDescriptor,
    limits: WireLimits,
}

impl AccountIdentityWire {
    pub fn new() -> Result<Self, AccountIdentityWireError> {
        let schema = WireSchemaPool::from_descriptor_set_json(include_bytes!("identity-descriptor.json"))?;
        let fingerprint_request = schema
            .message_by_name(FingerprintAccountIdentityRequest::FULL_NAME)
            .ok_or(AccountIdentityWireError::MissingDescriptor)?;
        let get_request = schema
            .message_by_name(GetAccountIdentityReceiptRequest::FULL_NAME)
            .ok_or(AccountIdentityWireError::MissingDescriptor)?;
        let probe = schema
            .message_by_name(AccountIdentityProbe::FULL_NAME)
            .ok_or(AccountIdentityWireError::MissingDescriptor)?;
        let limits = WireLimits::new(MAX_IDENTITY_WIRE_BYTES, MAX_WIRE_DEPTH, MAX_WIRE_FIELDS)?;
        Ok(Self {
            fingerprint_request,
            get_request,
            probe,
            limits,
        })
    }

    pub fn decode_fingerprint_request(
        &self,
        bytes: &[u8],
    ) -> Result<FingerprintAccountIdentityRequest, AccountIdentityWireError> {
        self.decode(&self.fingerprint_request, bytes)
    }

    pub fn decode_get_request(
        &self,
        bytes: &[u8],
    ) -> Result<GetAccountIdentityReceiptRequest, AccountIdentityWireError> {
        self.decode(&self.get_request, bytes)
    }

    pub fn decode_probe(&self, bytes: &[u8]) -> Result<AccountIdentityProbe, AccountIdentityWireError> {
        self.decode(&self.probe, bytes)
    }

    fn decode<T>(&self, descriptor: &WireMessageDescriptor, bytes: &[u8]) -> Result<T, AccountIdentityWireError>
    where
        T: buffa::Message,
    {
        preflight(descriptor, bytes, self.limits)?;
        T::decode_from_slice(bytes).map_err(|_| AccountIdentityWireError::Decode)
    }
}

#[derive(Debug, thiserror::Error)]
pub enum AccountIdentityWireError {
    #[error("account-identity wire descriptor is invalid: {0}")]
    Schema(#[from] trogon_proto_preflight::WireSchemaError),
    #[error("account-identity wire limits are invalid: {0}")]
    Limits(#[from] WireLimitsError),
    #[error("account-identity wire descriptor is missing a request type")]
    MissingDescriptor,
    #[error("account-identity protobuf failed strict preflight: {0}")]
    Preflight(#[from] trogon_proto_preflight::WirePreflightError),
    #[error("account-identity protobuf could not be decoded")]
    Decode,
}
