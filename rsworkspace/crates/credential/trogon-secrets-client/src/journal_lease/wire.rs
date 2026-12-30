use buffa::{Message, MessageName as _};
use trogon_proto_preflight::{WireLimits, WireMessageDescriptor, WireSchemaPool, preflight};
use trogonai_proto::sealing::v1::{JournalLeaseGrant, SealingLeaseReply};

use super::JournalLeaseError;
use super::constants::{MAX_GRANT_BYTES, MAX_REPLY_BYTES, WIRE_DEPTH, WIRE_FIELDS};

/// Strict protobuf decoding for journal lease replies and grants.
#[derive(Clone, Debug)]
pub(crate) struct JournalLeaseWire {
    reply: WireMessageDescriptor,
    grant: WireMessageDescriptor,
    reply_limits: WireLimits,
    grant_limits: WireLimits,
}

impl JournalLeaseWire {
    pub(crate) fn new() -> Result<Self, JournalLeaseWireError> {
        let schema = WireSchemaPool::from_descriptor_set_json(trogonai_proto::JOURNAL_LEASE_DESCRIPTOR)?;
        let reply = schema
            .message_by_name(SealingLeaseReply::FULL_NAME)
            .ok_or(JournalLeaseWireError::MissingReplyDescriptor)?;
        let grant = schema
            .message_by_name(JournalLeaseGrant::FULL_NAME)
            .ok_or(JournalLeaseWireError::MissingGrantDescriptor)?;
        Ok(Self {
            reply,
            grant,
            reply_limits: WireLimits::new(MAX_REPLY_BYTES, WIRE_DEPTH, WIRE_FIELDS)?,
            grant_limits: WireLimits::new(MAX_GRANT_BYTES, WIRE_DEPTH, WIRE_FIELDS)?,
        })
    }

    pub(crate) fn decode_reply(&self, bytes: &[u8]) -> Result<SealingLeaseReply, JournalLeaseError> {
        self.decode(&self.reply, bytes, self.reply_limits)
    }

    pub(crate) fn decode_grant(&self, bytes: &[u8]) -> Result<JournalLeaseGrant, JournalLeaseError> {
        self.decode(&self.grant, bytes, self.grant_limits)
    }

    fn decode<T: Message>(
        &self,
        descriptor: &WireMessageDescriptor,
        bytes: &[u8],
        limits: WireLimits,
    ) -> Result<T, JournalLeaseError> {
        preflight(descriptor, bytes, limits).map_err(|_| JournalLeaseError::MalformedReply)?;
        T::decode_from_slice(bytes).map_err(|_| JournalLeaseError::MalformedReply)
    }
}

#[derive(Debug, thiserror::Error)]
pub(crate) enum JournalLeaseWireError {
    #[error("invalid journal lease wire descriptor")]
    Schema(#[from] trogon_proto_preflight::WireSchemaError),
    #[error("invalid journal lease wire limits")]
    Limits(#[from] trogon_proto_preflight::WireLimitsError),
    #[error("journal lease reply descriptor is missing")]
    MissingReplyDescriptor,
    #[error("journal lease grant descriptor is missing")]
    MissingGrantDescriptor,
}
