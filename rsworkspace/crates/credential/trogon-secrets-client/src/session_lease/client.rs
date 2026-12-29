use std::sync::OnceLock;
use std::time::Duration;

use buffa::{Message, MessageField};
use bytes::Bytes;
use nkeys::XKey;
use trogon_nats::{DottedNatsToken, RequestClient, SubjectTokenViolationError, build_request_headers};
use trogon_sealing::{
    DataKey, DataKeyRef, LeaseForOpen, LeaseForSeal, NamingKey, OpenLease, SealLease, SealingUnits, SeriesId,
    ShareWraps, StoreName, StreamName, TenantId,
};
use trogon_std::time::{GetElapsed, GetNow};
use trogonai_proto::sealing::v1::sealing_lease_reply;
use trogonai_proto::sealing::v1::session_lease_grant;
use trogonai_proto::sealing::v1::session_lease_request;
use trogonai_proto::sealing::v1::{
    DataKeySeriesId, SealSessionLeaseRequest, SessionLeaseGrant, SessionLeaseKey, SessionLeaseRequest,
};
use zeroize::{Zeroize, Zeroizing};

use super::constants::{
    MAX_LIFETIME, MAX_REQUEST_BYTES, MAX_XKEY_BOX_BYTES, MIN_LIFETIME, MIN_XKEY_BOX_BYTES, REQUIRED_CUTOVER_SEQUENCE,
    SESSION_EVENTS_STORE, XKV1_PREFIX,
};
use super::session_lease_inbox_prefix;
use super::session_lease_subject;
use super::wire::SessionLeaseWire;
use super::{
    SessionInvalidationWatermark, SessionLeaseClientConfig, SessionLeaseError, SessionLeaseOperation,
    SessionLeaseRefusalReason,
};
use crate::ServiceXkey;

/// Asks the secrets service for one SESSION_EVENTS sealing lease over core
/// NATS request/reply.
///
/// Subjects are
/// `{tenant}.sealing.v1.lease.service.{id}.SESSION_EVENTS.{seal|open}`. The
/// NATS client must already be connected with
/// [`super::session_lease_inbox_prefix`] through
/// [`trogon_nats::connect_once_with_inbox_prefix`] (or `custom_inbox_prefix`)
/// so replies are `_INBOX.<tenant>.service.<id>.session-lease.<suffix>`. Each
/// call makes a fresh ephemeral xkey, opens the grant only with the
/// boot-pinned service xkey, checks the live invalidation watermark after the
/// reply, and never caches or falls back to plaintext.
#[derive(Clone)]
pub struct SessionLeaseClient<N, C, W> {
    nats: N,
    clock: C,
    config: SessionLeaseClientConfig,
    invalidations: W,
}

impl<N, C, W> SessionLeaseClient<N, C, W>
where
    N: RequestClient,
    C: GetNow + GetElapsed + Clone + Send + Sync + 'static,
    C::Instant: Send,
    W: SessionInvalidationWatermark,
{
    pub fn new(nats: N, clock: C, config: SessionLeaseClientConfig, invalidations: W) -> Self {
        Self {
            nats,
            clock,
            config,
            invalidations,
        }
    }

    pub fn config(&self) -> &SessionLeaseClientConfig {
        &self.config
    }

    /// Exact subject this client publishes for `operation`, for matching
    /// broker grants to the same tenant, service principal, store and op.
    pub fn subject_for(&self, operation: SessionLeaseOperation) -> String {
        session_lease_subject(self.config.tenant(), self.config.runtime_service(), operation)
    }

    pub fn subject_for_seal(&self) -> String {
        self.subject_for(SessionLeaseOperation::Seal)
    }

    pub fn subject_for_open(&self) -> String {
        self.subject_for(SessionLeaseOperation::Open)
    }

    /// Caller-scoped `_INBOX.` prefix required for the production transport.
    ///
    /// Pass to [`trogon_nats::connect_once_with_inbox_prefix`] before using
    /// this client against a live Session lease server.
    pub fn inbox_prefix(&self) -> Result<DottedNatsToken, SubjectTokenViolationError> {
        session_lease_inbox_prefix(self.config.tenant(), self.config.runtime_service())
    }

    /// The exact SESSION_EVENTS series this client is configured for.
    pub fn series(&self) -> SeriesId {
        session_events_series(self.config.tenant().as_str())
    }

    async fn lease_for_seal_inner(
        &self,
        series: &SeriesId,
        units: SealingUnits,
    ) -> Result<SealLease, SessionLeaseError> {
        if !self.config.permission().allows_seal() {
            return Err(SessionLeaseError::PermissionDenied);
        }
        if units.get() != 1 {
            return Err(SessionLeaseError::UnitsNotOne);
        }
        self.require_series(series)?;
        let request = SessionLeaseRequest {
            requester_xkey: String::new(),
            operation: Some(session_lease_request::Operation::Seal(Box::new(
                SealSessionLeaseRequest {
                    series_id: MessageField::some(DataKeySeriesId {
                        value: series.to_string(),
                    }),
                    requested_units: 1,
                },
            ))),
        };
        self.exchange(SessionLeaseOperation::Seal, request, |grant| {
            parse_seal_grant(grant, series)
        })
        .await
    }

    async fn lease_for_open_inner(
        &self,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> Result<OpenLease, SessionLeaseError> {
        self.require_series(key_ref.series_id())?;
        validate_wraps(wraps)?;
        let request = SessionLeaseRequest {
            requester_xkey: String::new(),
            operation: Some(session_lease_request::Operation::Open(Box::new(SessionLeaseKey {
                key_ref: MessageField::some(trogonai_proto::sealing::v1::DataKeyRef::from(key_ref)),
                wrapped_deks: Vec::<trogonai_proto::sealing::v1::DekWrap>::from(wraps),
            }))),
        };
        self.exchange(SessionLeaseOperation::Open, request, |grant| {
            parse_open_grant(grant, key_ref, wraps)
        })
        .await
    }

    fn require_series(&self, series: &SeriesId) -> Result<(), SessionLeaseError> {
        if series != &self.series() {
            return Err(SessionLeaseError::SeriesMismatch);
        }
        Ok(())
    }

    async fn exchange<T>(
        &self,
        operation: SessionLeaseOperation,
        mut request: SessionLeaseRequest,
        parse: impl FnOnce(&SessionLeaseGrant) -> Result<T, SessionLeaseError>,
    ) -> Result<T, SessionLeaseError> {
        let series = self.series();
        let watermark = || {
            self.invalidations
                .applied_revision(&series)
                .ok_or(SessionLeaseError::WatchUnavailable)
        };
        let before = watermark()?;
        let wire = session_lease_wire()?;
        let requester = XKey::new();
        request.requester_xkey = requester.public_key();
        let payload = request.encode_to_vec();
        if payload.len() > MAX_REQUEST_BYTES {
            return Err(SessionLeaseError::RequestTooLarge);
        }

        let subject = self.subject_for(operation);
        let sent_at = self.clock.now();
        let timeout = self.config.timeout().get();
        let headers = build_request_headers();
        let reply = tokio::time::timeout(
            timeout,
            self.nats
                .request_with_headers_and_timeout(subject, headers, Bytes::from(payload), timeout),
        )
        .await
        .map_err(|_| SessionLeaseError::Timeout)?
        .map_err(|_| SessionLeaseError::Request)?;
        if reply.payload.len() > super::constants::MAX_REPLY_BYTES {
            return Err(SessionLeaseError::MalformedReply);
        }

        let reply = wire.decode_reply(&reply.payload)?;
        let outcome = reply.outcome.ok_or(SessionLeaseError::MalformedReply)?;
        let sealed = match outcome {
            sealing_lease_reply::Outcome::Refusal(failure) => {
                let reason = failure
                    .reason
                    .as_known()
                    .and_then(SessionLeaseRefusalReason::from_wire)
                    .ok_or(SessionLeaseError::MalformedReply)?;
                return Err(SessionLeaseError::Refused(reason));
            }
            sealing_lease_reply::Outcome::XkeySealedGrant(sealed) => sealed,
        };
        if !sealed.starts_with(XKV1_PREFIX) || sealed.len() < MIN_XKEY_BOX_BYTES || sealed.len() > MAX_XKEY_BOX_BYTES {
            return Err(SessionLeaseError::MalformedReply);
        }

        let opened = open_grant_box(&requester, self.config.service_xkey(), &sealed)?;
        let mut grant = wire.decode_grant(&opened)?;
        drop(opened);
        let result = (|| {
            let lifetime = grant_lifetime(&grant)?;
            if grant.stream_cutover_sequence != REQUIRED_CUTOVER_SEQUENCE {
                return Err(SessionLeaseError::UnsupportedCutover);
            }
            let value = parse(&grant)?;
            if grant.issuer_invalidation_revision < before.max(watermark()?) {
                return Err(SessionLeaseError::StaleInvalidation);
            }
            if self.clock.elapsed(sent_at) >= lifetime {
                return Err(SessionLeaseError::Expired);
            }
            Ok(value)
        })();
        scrub_grant_secrets(&mut grant);
        result
    }
}

impl<N, C, W> LeaseForSeal for SessionLeaseClient<N, C, W>
where
    N: RequestClient,
    C: GetNow + GetElapsed + Clone + Send + Sync + 'static,
    C::Instant: Send,
    W: SessionInvalidationWatermark,
{
    type Error = SessionLeaseError;

    async fn lease_for_seal(&self, series: &SeriesId, units: SealingUnits) -> Result<SealLease, Self::Error> {
        self.lease_for_seal_inner(series, units).await
    }
}

impl<N, C, W> LeaseForOpen for SessionLeaseClient<N, C, W>
where
    N: RequestClient,
    C: GetNow + GetElapsed + Clone + Send + Sync + 'static,
    C::Instant: Send,
    W: SessionInvalidationWatermark,
{
    type Error = SessionLeaseError;

    async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        self.lease_for_open_inner(key_ref, wraps).await
    }
}

fn session_lease_wire() -> Result<&'static SessionLeaseWire, SessionLeaseError> {
    static WIRE: OnceLock<Result<SessionLeaseWire, String>> = OnceLock::new();
    match WIRE.get_or_init(|| SessionLeaseWire::new().map_err(|error| error.to_string())) {
        Ok(wire) => Ok(wire),
        Err(_) => Err(SessionLeaseError::MalformedReply),
    }
}

fn session_events_series(tenant: &str) -> SeriesId {
    let tenant =
        TenantId::new(tenant).unwrap_or_else(|_| unreachable!("TenantAccount is a validated account public key"));
    let store =
        StreamName::new(SESSION_EVENTS_STORE).unwrap_or_else(|_| unreachable!("SESSION_EVENTS is a valid stream name"));
    SeriesId::new(tenant, StoreName::from(store))
}

fn open_grant_box(
    requester: &XKey,
    service: &ServiceXkey,
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, SessionLeaseError> {
    let opened = Zeroizing::new(
        requester
            .open(sealed, service.key())
            .map_err(|_| SessionLeaseError::Unseal)?,
    );
    if opened.len() > super::constants::MAX_GRANT_BYTES {
        return Err(SessionLeaseError::MalformedReply);
    }
    Ok(opened)
}

fn grant_lifetime(grant: &SessionLeaseGrant) -> Result<Duration, SessionLeaseError> {
    let lifetime = grant.lifetime.as_option().ok_or(SessionLeaseError::MalformedReply)?;
    let lifetime = Duration::try_from(lifetime.clone()).map_err(|_| SessionLeaseError::MalformedReply)?;
    if lifetime < MIN_LIFETIME || lifetime > MAX_LIFETIME {
        return Err(SessionLeaseError::MalformedReply);
    }
    Ok(lifetime)
}

fn validate_wraps(wraps: &ShareWraps) -> Result<(), SessionLeaseError> {
    let shares = wraps.as_slice();
    if !(1..=2).contains(&shares.len())
        || matches!(shares, [a, b] if a.kek_ref() == b.kek_ref())
        || shares
            .iter()
            .any(|share| share.kek_ref().as_str().len() > 4096 || share.wrapped_dek().as_bytes().len() > 65_536)
    {
        return Err(SessionLeaseError::GrantMismatch);
    }
    Ok(())
}

fn parse_seal_grant(grant: &SessionLeaseGrant, expected_series: &SeriesId) -> Result<SealLease, SessionLeaseError> {
    let key = grant.key.as_option().ok_or(SessionLeaseError::GrantMismatch)?;
    let key_ref = key
        .key_ref
        .as_option()
        .ok_or(SessionLeaseError::GrantMismatch)
        .and_then(|wire| DataKeyRef::try_from(wire).map_err(|_| SessionLeaseError::GrantMismatch))?;
    if key_ref.series_id() != expected_series {
        return Err(SessionLeaseError::GrantMismatch);
    }
    let wraps = ShareWraps::try_from(key.wrapped_deks.as_slice()).map_err(|_| SessionLeaseError::GrantMismatch)?;
    validate_wraps(&wraps)?;
    let session_lease_grant::Operation::Seal(reservation) =
        grant.operation.as_ref().ok_or(SessionLeaseError::GrantMismatch)?
    else {
        return Err(SessionLeaseError::GrantMismatch);
    };
    if reservation.reserved_units != 1 {
        return Err(SessionLeaseError::GrantMismatch);
    }
    let data_key = DataKey::try_from_slice(key_ref, &grant.data_key).map_err(|_| SessionLeaseError::GrantMismatch)?;
    let naming_key =
        NamingKey::try_from_slice(&reservation.naming_key).map_err(|_| SessionLeaseError::GrantMismatch)?;
    Ok(SealLease::new(data_key, naming_key, wraps))
}

fn parse_open_grant(
    grant: &SessionLeaseGrant,
    expected_key: &DataKeyRef,
    expected_wraps: &ShareWraps,
) -> Result<OpenLease, SessionLeaseError> {
    let key = grant.key.as_option().ok_or(SessionLeaseError::GrantMismatch)?;
    let key_ref = key
        .key_ref
        .as_option()
        .ok_or(SessionLeaseError::GrantMismatch)
        .and_then(|wire| DataKeyRef::try_from(wire).map_err(|_| SessionLeaseError::GrantMismatch))?;
    if &key_ref != expected_key {
        return Err(SessionLeaseError::GrantMismatch);
    }
    let wraps = ShareWraps::try_from(key.wrapped_deks.as_slice()).map_err(|_| SessionLeaseError::GrantMismatch)?;
    if &wraps != expected_wraps {
        return Err(SessionLeaseError::GrantMismatch);
    }
    let session_lease_grant::Operation::Open(_) = grant.operation.as_ref().ok_or(SessionLeaseError::GrantMismatch)?
    else {
        return Err(SessionLeaseError::GrantMismatch);
    };
    let data_key = DataKey::try_from_slice(key_ref, &grant.data_key).map_err(|_| SessionLeaseError::GrantMismatch)?;
    Ok(OpenLease::new(data_key, wraps))
}

fn scrub_grant_secrets(grant: &mut SessionLeaseGrant) {
    grant.data_key.zeroize();
    if let Some(session_lease_grant::Operation::Seal(reservation)) = grant.operation.as_mut() {
        reservation.naming_key.zeroize();
    }
    // Drop wrap bytes with the key field rather than mutating MessageField in place.
    grant.key = MessageField::none();
}

#[cfg(test)]
mod tests;
