//! Strict service-side managed provider journal sealing lease wire codec.
//!
//! Decodes authenticated `JournalLeaseRequest` bodies against a trusted
//! journal series whose store matches the boot-pinned [`JournalStore`], and
//! encodes `SealingLeaseReply` outcomes that either refuse safely or carry an
//! xkv1 box of one `JournalLeaseGrant`. The server checks the authorized
//! subject and operation before calling custody. Session lease wire stays
//! independent: this codec never accepts `SESSION_EVENTS` or the sibling
//! journal store.

mod constants;

#[cfg(test)]
mod tests;

use std::time::Duration;

use buffa::{EnumValue, Message as _, MessageField, MessageName as _};
use buffa_types::google::protobuf::{Duration as ProtoDuration, Empty};
use nkeys::XKey;
use trogon_key_custody::journal_generation::JournalStore;
use trogon_proto_preflight::{WireLimits, WireLimitsError, WireMessageDescriptor, WireSchemaPool, preflight};
use trogon_sealing::{
    DataKeyRef, DataKeyRefError, OpenLease, SealLease, SeriesId, ShareWraps, ShareWrapsError, StoreName,
};
use trogonai_proto::sealing::v1::journal_lease_grant;
use trogonai_proto::sealing::v1::journal_lease_request;
use trogonai_proto::sealing::v1::sealing_lease_reply;
use trogonai_proto::sealing::v1::{
    JournalLeaseGrant, JournalLeaseKey, JournalLeaseRequest as WireJournalLeaseRequest, SealLeaseReservation,
    SealingLeaseFailure, SealingLeaseRefusal, SealingLeaseReply,
};
use zeroize::{Zeroize, Zeroizing};

use crate::RequesterXkey;

pub use constants::{
    JOURNAL_SEAL_UNITS, MAX_GRANT_BYTES, MAX_KEK_REF_BYTES, MAX_LIFETIME_SECS, MAX_REPLY_BYTES, MAX_REQUEST_BYTES,
    MAX_WRAPPED_DEK_BYTES, MAX_XKEY_BOX_BYTES, MIN_LIFETIME_SECS, MIN_XKEY_BOX_BYTES, STREAM_CUTOVER_SEQUENCE,
};

use constants::{MAX_WIRE_DEPTH, MAX_WIRE_FIELDS, XKEY_BOX_PREFIX};

/// Strict protobuf codec for one boot-pinned managed journal store.
#[derive(Clone, Debug)]
pub struct JournalLeaseWire {
    store: JournalStore,
    request: WireMessageDescriptor,
    limits: WireLimits,
}

/// Validated journal lease request after strict preflight and series checks.
#[derive(Clone, Debug)]
pub struct JournalLeaseRequest {
    requester_xkey: RequesterXkey,
    operation: JournalLeaseOperation,
}

/// The sealed request arm after validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum JournalLeaseOperation {
    /// Reserve exactly one unit against the current trusted series generation.
    Seal,
    /// Open the exact stored generation and ordered wraps.
    Open { key_ref: DataKeyRef, wraps: ShareWraps },
}

impl JournalLeaseRequest {
    /// Ephemeral public curve key the reply must seal to.
    pub fn requester_xkey(&self) -> &RequesterXkey {
        &self.requester_xkey
    }

    /// Seal or open arm selected by the requester.
    pub fn operation(&self) -> &JournalLeaseOperation {
        &self.operation
    }
}

impl JournalLeaseWire {
    /// Loads the journal lease descriptors and binds one store for the process.
    ///
    /// The store is independent of every request body: decode and encode reject
    /// any series whose stream token is not `store.as_str()`.
    pub fn new(store: JournalStore) -> Result<Self, JournalLeaseWireError> {
        let schema = WireSchemaPool::from_descriptor_set_json(trogonai_proto::JOURNAL_LEASE_DESCRIPTOR)?;
        let request = schema
            .message_by_name(WireJournalLeaseRequest::FULL_NAME)
            .ok_or(JournalLeaseWireError::MissingDescriptor)?;
        let limits = WireLimits::new(MAX_REQUEST_BYTES, MAX_WIRE_DEPTH, MAX_WIRE_FIELDS)?;
        Ok(Self { store, request, limits })
    }

    /// Boot-pinned journal store this codec accepts.
    pub const fn store(&self) -> JournalStore {
        self.store
    }

    /// Decodes a request body against the exact trusted series.
    pub fn decode_request(
        &self,
        bytes: &[u8],
        trusted_series: &SeriesId,
    ) -> Result<JournalLeaseRequest, JournalLeaseWireError> {
        self.ensure_bound_series(trusted_series)?;
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(JournalLeaseWireError::RequestTooLarge);
        }
        preflight(&self.request, bytes, self.limits)?;
        let wire = WireJournalLeaseRequest::decode_from_slice(bytes).map_err(|_| JournalLeaseWireError::Decode)?;
        let requester_xkey =
            RequesterXkey::parse(&wire.requester_xkey).map_err(|_| JournalLeaseWireError::RequesterXkey)?;
        let operation = match wire.operation {
            Some(journal_lease_request::Operation::Seal(seal)) => {
                let series_id = seal
                    .series_id
                    .as_option()
                    .ok_or(JournalLeaseWireError::Series)?
                    .value
                    .parse::<SeriesId>()
                    .map_err(|_| JournalLeaseWireError::Series)?;
                if &series_id != trusted_series {
                    return Err(JournalLeaseWireError::Series);
                }
                self.ensure_bound_series(&series_id)?;
                if seal.requested_units != JOURNAL_SEAL_UNITS {
                    return Err(JournalLeaseWireError::Units);
                }
                JournalLeaseOperation::Seal
            }
            Some(journal_lease_request::Operation::Open(open)) => {
                let (key_ref, wraps) = self.validate_open_key(&open, trusted_series)?;
                JournalLeaseOperation::Open { key_ref, wraps }
            }
            None => return Err(JournalLeaseWireError::Operation),
        };
        Ok(JournalLeaseRequest {
            requester_xkey,
            operation,
        })
    }

    /// Encodes a sealed seal-lease grant reply for the requester.
    pub fn encode_seal_reply(
        &self,
        service: &XKey,
        recipient: &RequesterXkey,
        lease: &SealLease,
        lifetime: Duration,
        issuer_invalidation_revision: u64,
    ) -> Result<Vec<u8>, JournalLeaseWireError> {
        self.ensure_bound_series(lease.key_ref().series_id())?;
        let lifetime = proto_lifetime(lifetime)?;
        let mut grant = JournalLeaseGrant {
            key: MessageField::some(journal_key(lease.key_ref(), &lease.wraps)),
            data_key: lease.data_key.expose_secret().to_vec(),
            lifetime: MessageField::some(lifetime),
            issuer_invalidation_revision,
            stream_cutover_sequence: STREAM_CUTOVER_SEQUENCE,
            operation: Some(journal_lease_grant::Operation::Seal(Box::new(SealLeaseReservation {
                naming_key: lease.naming_key.expose_secret().to_vec(),
                reserved_units: JOURNAL_SEAL_UNITS,
            }))),
        };
        let reply = seal_grant(service, recipient, &mut grant)?;
        Ok(reply)
    }

    /// Encodes a sealed open-lease grant reply for the requester.
    pub fn encode_open_reply(
        &self,
        service: &XKey,
        recipient: &RequesterXkey,
        lease: &OpenLease,
        lifetime: Duration,
        issuer_invalidation_revision: u64,
    ) -> Result<Vec<u8>, JournalLeaseWireError> {
        self.ensure_bound_series(lease.key_ref().series_id())?;
        let lifetime = proto_lifetime(lifetime)?;
        let mut grant = JournalLeaseGrant {
            key: MessageField::some(journal_key(lease.key_ref(), &lease.wraps)),
            data_key: lease.data_key.expose_secret().to_vec(),
            lifetime: MessageField::some(lifetime),
            issuer_invalidation_revision,
            stream_cutover_sequence: STREAM_CUTOVER_SEQUENCE,
            operation: Some(journal_lease_grant::Operation::Open(Box::<Empty>::default())),
        };
        let reply = seal_grant(service, recipient, &mut grant)?;
        Ok(reply)
    }

    fn ensure_bound_series(&self, series: &SeriesId) -> Result<(), JournalLeaseWireError> {
        match series.store() {
            StoreName::Stream(stream) if stream.as_str() == self.store.as_str() => Ok(()),
            _ => Err(JournalLeaseWireError::Series),
        }
    }

    fn validate_open_key(
        &self,
        open: &JournalLeaseKey,
        trusted_series: &SeriesId,
    ) -> Result<(DataKeyRef, ShareWraps), JournalLeaseWireError> {
        let wire_key = open.key_ref.as_option().ok_or(JournalLeaseWireError::KeyRef)?;
        let key_ref = DataKeyRef::try_from(wire_key).map_err(JournalLeaseWireError::from)?;
        if key_ref.series_id() != trusted_series {
            return Err(JournalLeaseWireError::Series);
        }
        self.ensure_bound_series(key_ref.series_id())?;
        let wrap_count = open.wrapped_deks.len();
        if !(1..=2).contains(&wrap_count) {
            return Err(JournalLeaseWireError::Wraps);
        }
        for wrap in &open.wrapped_deks {
            let kek = wrap
                .kek_ref
                .as_option()
                .ok_or(JournalLeaseWireError::Wraps)?
                .value
                .as_str();
            if kek.is_empty() || kek.len() > MAX_KEK_REF_BYTES {
                return Err(JournalLeaseWireError::Wraps);
            }
            if wrap.wrapped_dek.is_empty() || wrap.wrapped_dek.len() > MAX_WRAPPED_DEK_BYTES {
                return Err(JournalLeaseWireError::Wraps);
            }
        }
        if wrap_count == 2 {
            let left = open.wrapped_deks[0]
                .kek_ref
                .as_option()
                .map(|kek| kek.value.as_str())
                .ok_or(JournalLeaseWireError::Wraps)?;
            let right = open.wrapped_deks[1]
                .kek_ref
                .as_option()
                .map(|kek| kek.value.as_str())
                .ok_or(JournalLeaseWireError::Wraps)?;
            if left == right {
                return Err(JournalLeaseWireError::Wraps);
            }
        }
        let wraps = ShareWraps::try_from(open.wrapped_deks.as_slice()).map_err(JournalLeaseWireError::from)?;
        Ok((key_ref, wraps))
    }
}

/// Encodes a refusal reply that grants no key access.
pub fn encode_refusal(reason: SealingLeaseRefusal) -> Result<Vec<u8>, JournalLeaseWireError> {
    if matches!(reason, SealingLeaseRefusal::Unspecified) {
        return Err(JournalLeaseWireError::Refusal);
    }
    let reply = SealingLeaseReply {
        outcome: Some(sealing_lease_reply::Outcome::Refusal(Box::new(SealingLeaseFailure {
            reason: EnumValue::from(reason),
        }))),
    };
    let encoded = reply.encode_to_vec();
    if encoded.len() > MAX_REPLY_BYTES {
        return Err(JournalLeaseWireError::ReplyTooLarge);
    }
    Ok(encoded)
}

fn seal_grant(
    service: &XKey,
    recipient: &RequesterXkey,
    grant: &mut JournalLeaseGrant,
) -> Result<Vec<u8>, JournalLeaseWireError> {
    let mut plaintext = Zeroizing::new(grant.encode_to_vec());
    scrub_grant(grant);
    if plaintext.len() > MAX_GRANT_BYTES {
        plaintext.zeroize();
        return Err(JournalLeaseWireError::GrantTooLarge);
    }
    let sealed = service
        .seal(plaintext.as_slice(), recipient.key())
        .map_err(|_| JournalLeaseWireError::Seal)?;
    plaintext.zeroize();
    if !sealed.starts_with(XKEY_BOX_PREFIX) || sealed.len() < MIN_XKEY_BOX_BYTES || sealed.len() > MAX_XKEY_BOX_BYTES {
        return Err(JournalLeaseWireError::Seal);
    }
    let reply = SealingLeaseReply {
        outcome: Some(sealing_lease_reply::Outcome::XkeySealedGrant(sealed)),
    };
    let encoded = reply.encode_to_vec();
    if encoded.len() > MAX_REPLY_BYTES {
        return Err(JournalLeaseWireError::ReplyTooLarge);
    }
    Ok(encoded)
}

fn scrub_grant(grant: &mut JournalLeaseGrant) {
    grant.data_key.zeroize();
    grant.data_key.clear();
    if let Some(journal_lease_grant::Operation::Seal(reservation)) = grant.operation.as_mut() {
        reservation.naming_key.zeroize();
        reservation.naming_key.clear();
    }
}

fn journal_key(key_ref: &DataKeyRef, wraps: &ShareWraps) -> JournalLeaseKey {
    JournalLeaseKey {
        key_ref: MessageField::some(trogonai_proto::sealing::v1::DataKeyRef::from(key_ref)),
        wrapped_deks: Vec::<trogonai_proto::sealing::v1::DekWrap>::from(wraps),
    }
}

fn proto_lifetime(lifetime: Duration) -> Result<ProtoDuration, JournalLeaseWireError> {
    if lifetime < Duration::from_secs(MIN_LIFETIME_SECS) || lifetime > Duration::from_secs(MAX_LIFETIME_SECS) {
        return Err(JournalLeaseWireError::Lifetime);
    }
    Ok(ProtoDuration {
        seconds: i64::try_from(lifetime.as_secs()).map_err(|_| JournalLeaseWireError::Lifetime)?,
        nanos: i32::try_from(lifetime.subsec_nanos()).map_err(|_| JournalLeaseWireError::Lifetime)?,
        ..ProtoDuration::default()
    })
}

/// Why journal lease wire validation or encoding refused.
#[derive(Debug, thiserror::Error)]
pub enum JournalLeaseWireError {
    #[error("journal lease wire descriptor is invalid: {0}")]
    Schema(#[from] trogon_proto_preflight::WireSchemaError),
    #[error("journal lease wire limits are invalid: {0}")]
    Limits(#[from] WireLimitsError),
    #[error("journal lease wire descriptor is missing the request type")]
    MissingDescriptor,
    #[error("journal lease request failed strict preflight: {0}")]
    Preflight(#[from] trogon_proto_preflight::WirePreflightError),
    #[error("journal lease request could not be decoded")]
    Decode,
    #[error("journal lease request exceeds the accepted size")]
    RequestTooLarge,
    #[error("journal lease reply exceeds the accepted size")]
    ReplyTooLarge,
    #[error("journal lease grant exceeds the accepted sealed size")]
    GrantTooLarge,
    #[error("journal lease requester xkey is not a curve public key")]
    RequesterXkey,
    #[error("journal lease request omits a required operation")]
    Operation,
    #[error("journal lease request series does not match the boot-pinned journal store")]
    Series,
    #[error("journal seal request must reserve exactly one unit")]
    Units,
    #[error("journal open request key reference is invalid")]
    KeyRef,
    #[error("journal open request wraps are invalid")]
    Wraps,
    #[error("journal lease lifetime must be between 54 and 60 seconds")]
    Lifetime,
    #[error("journal lease refusal reason is unspecified")]
    Refusal,
    #[error("journal lease grant could not be sealed to the requester")]
    Seal,
    #[error("journal open key reference is invalid: {0}")]
    DataKeyRef(#[from] DataKeyRefError),
    #[error("journal open wraps are invalid: {0}")]
    ShareWraps(#[from] ShareWrapsError),
}
