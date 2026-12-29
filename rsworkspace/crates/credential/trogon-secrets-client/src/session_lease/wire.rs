use buffa::{Message, MessageName as _};
use trogon_proto_preflight::{WireLimits, WireMessageDescriptor, WireSchemaPool, preflight};
use trogonai_proto::sealing::v1::{SealingLeaseReply, SessionLeaseGrant};

use super::SessionLeaseError;
use super::constants::{MAX_GRANT_BYTES, MAX_REPLY_BYTES, WIRE_DEPTH, WIRE_FIELDS};

/// Strict protobuf decoding for Session lease replies and grants.
///
/// Preflight runs before the ordinary decoder can discard unknown fields or
/// merge duplicates. Regenerate `session-lease-descriptor.json` with:
///
/// ```text
/// buf build proto --as-file-descriptor-set --exclude-source-info \
///   --path proto/trogonai/platform/sealing/v1/session_lease.proto \
///   --path proto/trogonai/platform/sealing/v1/sealing_lease.proto \
///   -o rsworkspace/crates/platform/trogonai-proto/src/session-lease-descriptor.json
/// ```
#[derive(Clone, Debug)]
pub(crate) struct SessionLeaseWire {
    reply: WireMessageDescriptor,
    grant: WireMessageDescriptor,
    reply_limits: WireLimits,
    grant_limits: WireLimits,
}

impl SessionLeaseWire {
    pub(crate) fn new() -> Result<Self, SessionLeaseWireError> {
        let schema = WireSchemaPool::from_descriptor_set_json(trogonai_proto::SESSION_LEASE_DESCRIPTOR)?;
        let reply = schema
            .message_by_name(SealingLeaseReply::FULL_NAME)
            .ok_or(SessionLeaseWireError::MissingReplyDescriptor)?;
        let grant = schema
            .message_by_name(SessionLeaseGrant::FULL_NAME)
            .ok_or(SessionLeaseWireError::MissingGrantDescriptor)?;
        Ok(Self {
            reply,
            grant,
            reply_limits: WireLimits::new(MAX_REPLY_BYTES, WIRE_DEPTH, WIRE_FIELDS)?,
            grant_limits: WireLimits::new(MAX_GRANT_BYTES, WIRE_DEPTH, WIRE_FIELDS)?,
        })
    }

    pub(crate) fn decode_reply(&self, bytes: &[u8]) -> Result<SealingLeaseReply, SessionLeaseError> {
        self.decode(&self.reply, bytes, self.reply_limits)
    }

    pub(crate) fn decode_grant(&self, bytes: &[u8]) -> Result<SessionLeaseGrant, SessionLeaseError> {
        self.decode(&self.grant, bytes, self.grant_limits)
    }

    fn decode<T: Message>(
        &self,
        descriptor: &WireMessageDescriptor,
        bytes: &[u8],
        limits: WireLimits,
    ) -> Result<T, SessionLeaseError> {
        preflight(descriptor, bytes, limits).map_err(|_| SessionLeaseError::MalformedReply)?;
        T::decode_from_slice(bytes).map_err(|_| SessionLeaseError::MalformedReply)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionLeaseWireError {
    #[error("invalid session lease wire descriptor")]
    Schema(#[from] trogon_proto_preflight::WireSchemaError),
    #[error("invalid session lease wire limits")]
    Limits(#[from] trogon_proto_preflight::WireLimitsError),
    #[error("session lease reply descriptor is missing")]
    MissingReplyDescriptor,
    #[error("session lease grant descriptor is missing")]
    MissingGrantDescriptor,
}
