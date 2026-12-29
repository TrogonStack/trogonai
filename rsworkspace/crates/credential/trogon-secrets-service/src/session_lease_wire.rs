//! Strict service-side Session sealing lease wire codec.
//!
//! Decodes authenticated `SessionLeaseRequest` bodies against a trusted
//! `SESSION_EVENTS` series, and encodes `SealingLeaseReply` outcomes that
//! either refuse safely or carry an xkv1 box of one `SessionLeaseGrant`.
//! The server checks the authorized subject and operation before calling custody.

mod constants;

#[cfg(test)]
mod tests;

use std::time::Duration;

use buffa::{EnumValue, Message as _, MessageField, MessageName as _};
use buffa_types::google::protobuf::{Duration as ProtoDuration, Empty};
use nkeys::XKey;
use trogon_proto_preflight::{WireLimits, WireLimitsError, WireMessageDescriptor, WireSchemaPool, preflight};
use trogon_sealing::{
    DataKeyRef, DataKeyRefError, OpenLease, SealLease, SeriesId, ShareWraps, ShareWrapsError, StoreName,
};
use trogonai_proto::sealing::v1::sealing_lease_reply;
use trogonai_proto::sealing::v1::session_lease_grant;
use trogonai_proto::sealing::v1::session_lease_request;
use trogonai_proto::sealing::v1::{
    SealLeaseReservation, SealingLeaseFailure, SealingLeaseRefusal, SealingLeaseReply, SessionLeaseGrant,
    SessionLeaseKey, SessionLeaseRequest as WireSessionLeaseRequest,
};
use zeroize::{Zeroize, Zeroizing};

use crate::RequesterXkey;

pub use constants::{
    MAX_GRANT_BYTES, MAX_KEK_REF_BYTES, MAX_LIFETIME_SECS, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, MAX_WRAPPED_DEK_BYTES,
    MAX_XKEY_BOX_BYTES, MIN_LIFETIME_SECS, MIN_XKEY_BOX_BYTES, SESSION_EVENTS, SESSION_SEAL_UNITS,
    STREAM_CUTOVER_SEQUENCE,
};

use constants::{MAX_WIRE_DEPTH, MAX_WIRE_FIELDS, XKEY_BOX_PREFIX};

/// Strict protobuf codec for Session lease requests and sealed replies.
#[derive(Clone, Debug)]
pub struct SessionLeaseWire {
    request: WireMessageDescriptor,
    limits: WireLimits,
}

/// Validated Session lease request after strict preflight and series checks.
#[derive(Clone, Debug)]
pub struct SessionLeaseRequest {
    requester_xkey: RequesterXkey,
    operation: SessionLeaseOperation,
}

/// The sealed request arm after validation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SessionLeaseOperation {
    /// Reserve exactly one unit against the current trusted series generation.
    Seal,
    /// Open the exact stored generation and ordered wraps.
    Open { key_ref: DataKeyRef, wraps: ShareWraps },
}

impl SessionLeaseRequest {
    /// Ephemeral public curve key the reply must seal to.
    pub fn requester_xkey(&self) -> &RequesterXkey {
        &self.requester_xkey
    }

    /// Seal or open arm selected by the requester.
    pub fn operation(&self) -> &SessionLeaseOperation {
        &self.operation
    }
}

impl SessionLeaseWire {
    /// Loads the Session lease descriptors and wire size limits.
    pub fn new() -> Result<Self, SessionLeaseWireError> {
        let schema = WireSchemaPool::from_descriptor_set_json(trogonai_proto::SESSION_LEASE_DESCRIPTOR)?;
        let request = schema
            .message_by_name(WireSessionLeaseRequest::FULL_NAME)
            .ok_or(SessionLeaseWireError::MissingDescriptor)?;
        let limits = WireLimits::new(MAX_REQUEST_BYTES, MAX_WIRE_DEPTH, MAX_WIRE_FIELDS)?;
        Ok(Self { request, limits })
    }

    /// Decodes a request body against the exact trusted series.
    pub fn decode_request(
        &self,
        bytes: &[u8],
        trusted_series: &SeriesId,
    ) -> Result<SessionLeaseRequest, SessionLeaseWireError> {
        ensure_session_series(trusted_series)?;
        if bytes.len() > MAX_REQUEST_BYTES {
            return Err(SessionLeaseWireError::RequestTooLarge);
        }
        preflight(&self.request, bytes, self.limits)?;
        let wire = WireSessionLeaseRequest::decode_from_slice(bytes).map_err(|_| SessionLeaseWireError::Decode)?;
        let requester_xkey =
            RequesterXkey::parse(&wire.requester_xkey).map_err(|_| SessionLeaseWireError::RequesterXkey)?;
        let operation = match wire.operation {
            Some(session_lease_request::Operation::Seal(seal)) => {
                let series_id = seal
                    .series_id
                    .as_option()
                    .ok_or(SessionLeaseWireError::Series)?
                    .value
                    .parse::<SeriesId>()
                    .map_err(|_| SessionLeaseWireError::Series)?;
                if &series_id != trusted_series {
                    return Err(SessionLeaseWireError::Series);
                }
                if seal.requested_units != SESSION_SEAL_UNITS {
                    return Err(SessionLeaseWireError::Units);
                }
                SessionLeaseOperation::Seal
            }
            Some(session_lease_request::Operation::Open(open)) => {
                let (key_ref, wraps) = validate_open_key(&open, trusted_series)?;
                SessionLeaseOperation::Open { key_ref, wraps }
            }
            None => return Err(SessionLeaseWireError::Operation),
        };
        Ok(SessionLeaseRequest {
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
    ) -> Result<Vec<u8>, SessionLeaseWireError> {
        ensure_session_series(lease.key_ref().series_id())?;
        let lifetime = proto_lifetime(lifetime)?;
        let mut grant = SessionLeaseGrant {
            key: MessageField::some(session_key(lease.key_ref(), &lease.wraps)),
            data_key: lease.data_key.expose_secret().to_vec(),
            lifetime: MessageField::some(lifetime),
            issuer_invalidation_revision,
            stream_cutover_sequence: STREAM_CUTOVER_SEQUENCE,
            operation: Some(session_lease_grant::Operation::Seal(Box::new(SealLeaseReservation {
                naming_key: lease.naming_key.expose_secret().to_vec(),
                reserved_units: SESSION_SEAL_UNITS,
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
    ) -> Result<Vec<u8>, SessionLeaseWireError> {
        ensure_session_series(lease.key_ref().series_id())?;
        let lifetime = proto_lifetime(lifetime)?;
        let mut grant = SessionLeaseGrant {
            key: MessageField::some(session_key(lease.key_ref(), &lease.wraps)),
            data_key: lease.data_key.expose_secret().to_vec(),
            lifetime: MessageField::some(lifetime),
            issuer_invalidation_revision,
            stream_cutover_sequence: STREAM_CUTOVER_SEQUENCE,
            operation: Some(session_lease_grant::Operation::Open(Box::<Empty>::default())),
        };
        let reply = seal_grant(service, recipient, &mut grant)?;
        Ok(reply)
    }
}

/// Encodes a refusal reply that grants no key access.
pub fn encode_refusal(reason: SealingLeaseRefusal) -> Result<Vec<u8>, SessionLeaseWireError> {
    if matches!(reason, SealingLeaseRefusal::Unspecified) {
        return Err(SessionLeaseWireError::Refusal);
    }
    let reply = SealingLeaseReply {
        outcome: Some(sealing_lease_reply::Outcome::Refusal(Box::new(SealingLeaseFailure {
            reason: EnumValue::from(reason),
        }))),
    };
    let encoded = reply.encode_to_vec();
    if encoded.len() > MAX_REPLY_BYTES {
        return Err(SessionLeaseWireError::ReplyTooLarge);
    }
    Ok(encoded)
}

fn seal_grant(
    service: &XKey,
    recipient: &RequesterXkey,
    grant: &mut SessionLeaseGrant,
) -> Result<Vec<u8>, SessionLeaseWireError> {
    let mut plaintext = Zeroizing::new(grant.encode_to_vec());
    scrub_grant(grant);
    if plaintext.len() > MAX_GRANT_BYTES {
        plaintext.zeroize();
        return Err(SessionLeaseWireError::GrantTooLarge);
    }
    let sealed = service
        .seal(plaintext.as_slice(), recipient.key())
        .map_err(|_| SessionLeaseWireError::Seal)?;
    plaintext.zeroize();
    if !sealed.starts_with(XKEY_BOX_PREFIX) || sealed.len() < MIN_XKEY_BOX_BYTES || sealed.len() > MAX_XKEY_BOX_BYTES {
        return Err(SessionLeaseWireError::Seal);
    }
    let reply = SealingLeaseReply {
        outcome: Some(sealing_lease_reply::Outcome::XkeySealedGrant(sealed)),
    };
    let encoded = reply.encode_to_vec();
    if encoded.len() > MAX_REPLY_BYTES {
        return Err(SessionLeaseWireError::ReplyTooLarge);
    }
    Ok(encoded)
}

fn scrub_grant(grant: &mut SessionLeaseGrant) {
    grant.data_key.zeroize();
    grant.data_key.clear();
    if let Some(session_lease_grant::Operation::Seal(reservation)) = grant.operation.as_mut() {
        reservation.naming_key.zeroize();
        reservation.naming_key.clear();
    }
}

fn session_key(key_ref: &DataKeyRef, wraps: &ShareWraps) -> SessionLeaseKey {
    SessionLeaseKey {
        key_ref: MessageField::some(trogonai_proto::sealing::v1::DataKeyRef::from(key_ref)),
        wrapped_deks: Vec::<trogonai_proto::sealing::v1::DekWrap>::from(wraps),
    }
}

fn validate_open_key(
    open: &SessionLeaseKey,
    trusted_series: &SeriesId,
) -> Result<(DataKeyRef, ShareWraps), SessionLeaseWireError> {
    let wire_key = open.key_ref.as_option().ok_or(SessionLeaseWireError::KeyRef)?;
    let key_ref = DataKeyRef::try_from(wire_key).map_err(SessionLeaseWireError::from)?;
    if key_ref.series_id() != trusted_series {
        return Err(SessionLeaseWireError::Series);
    }
    let wrap_count = open.wrapped_deks.len();
    if !(1..=2).contains(&wrap_count) {
        return Err(SessionLeaseWireError::Wraps);
    }
    for wrap in &open.wrapped_deks {
        let kek = wrap
            .kek_ref
            .as_option()
            .ok_or(SessionLeaseWireError::Wraps)?
            .value
            .as_str();
        if kek.is_empty() || kek.len() > MAX_KEK_REF_BYTES {
            return Err(SessionLeaseWireError::Wraps);
        }
        if wrap.wrapped_dek.is_empty() || wrap.wrapped_dek.len() > MAX_WRAPPED_DEK_BYTES {
            return Err(SessionLeaseWireError::Wraps);
        }
    }
    if wrap_count == 2 {
        let left = open.wrapped_deks[0]
            .kek_ref
            .as_option()
            .map(|kek| kek.value.as_str())
            .ok_or(SessionLeaseWireError::Wraps)?;
        let right = open.wrapped_deks[1]
            .kek_ref
            .as_option()
            .map(|kek| kek.value.as_str())
            .ok_or(SessionLeaseWireError::Wraps)?;
        if left == right {
            return Err(SessionLeaseWireError::Wraps);
        }
    }
    let wraps = ShareWraps::try_from(open.wrapped_deks.as_slice()).map_err(SessionLeaseWireError::from)?;
    Ok((key_ref, wraps))
}

fn ensure_session_series(series: &SeriesId) -> Result<(), SessionLeaseWireError> {
    match series.store() {
        StoreName::Stream(stream) if stream.as_str() == SESSION_EVENTS => Ok(()),
        _ => Err(SessionLeaseWireError::Series),
    }
}

fn proto_lifetime(lifetime: Duration) -> Result<ProtoDuration, SessionLeaseWireError> {
    if lifetime < Duration::from_secs(MIN_LIFETIME_SECS) || lifetime > Duration::from_secs(MAX_LIFETIME_SECS) {
        return Err(SessionLeaseWireError::Lifetime);
    }
    Ok(ProtoDuration {
        seconds: i64::try_from(lifetime.as_secs()).map_err(|_| SessionLeaseWireError::Lifetime)?,
        nanos: i32::try_from(lifetime.subsec_nanos()).map_err(|_| SessionLeaseWireError::Lifetime)?,
        ..ProtoDuration::default()
    })
}

/// Why Session lease wire validation or encoding refused.
#[derive(Debug, thiserror::Error)]
pub enum SessionLeaseWireError {
    #[error("session lease wire descriptor is invalid: {0}")]
    Schema(#[from] trogon_proto_preflight::WireSchemaError),
    #[error("session lease wire limits are invalid: {0}")]
    Limits(#[from] WireLimitsError),
    #[error("session lease wire descriptor is missing the request type")]
    MissingDescriptor,
    #[error("session lease request failed strict preflight: {0}")]
    Preflight(#[from] trogon_proto_preflight::WirePreflightError),
    #[error("session lease request could not be decoded")]
    Decode,
    #[error("session lease request exceeds the accepted size")]
    RequestTooLarge,
    #[error("session lease reply exceeds the accepted size")]
    ReplyTooLarge,
    #[error("session lease grant exceeds the accepted sealed size")]
    GrantTooLarge,
    #[error("session lease requester xkey is not a curve public key")]
    RequesterXkey,
    #[error("session lease request omits a required operation")]
    Operation,
    #[error("session lease request series does not match the trusted SESSION_EVENTS series")]
    Series,
    #[error("session seal request must reserve exactly one unit")]
    Units,
    #[error("session open request key reference is invalid")]
    KeyRef,
    #[error("session open request wraps are invalid")]
    Wraps,
    #[error("session lease lifetime must be between 54 and 60 seconds")]
    Lifetime,
    #[error("session lease refusal reason is unspecified")]
    Refusal,
    #[error("session lease grant could not be sealed to the requester")]
    Seal,
    #[error("session open key reference is invalid: {0}")]
    DataKeyRef(#[from] DataKeyRefError),
    #[error("session open wraps are invalid: {0}")]
    ShareWraps(#[from] ShareWrapsError),
}
