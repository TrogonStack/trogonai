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
use trogonai_proto::sealing::v1::DataKeySeriesId;
use trogonai_proto::sealing::v1::sealing_lease_reply;
use zeroize::Zeroize;

use super::constants::{MAX_REQUEST_BYTES, REQUIRED_CUTOVER_SEQUENCE};
use super::journal_lease_inbox_prefix;
use super::journal_lease_subject;
use super::wire::JournalLeaseWire;
use super::{
    JournalInvalidationWatermark, JournalLeaseClientConfig, JournalLeaseError, JournalLeaseOperation,
    JournalLeaseRefusalReason, JournalLeaseStore,
};
use crate::sealing_lease_transport::{
    GrantBoxError, grant_lifetime_secs, open_xkv1_grant, share_wraps_within_lease_bounds, xkv1_box_framing_ok,
};
use trogonai_proto::sealing::v1::{
    JournalLeaseGrant, JournalLeaseKey, JournalLeaseRequest, SealJournalLeaseRequest, journal_lease_grant,
    journal_lease_request,
};

/// Asks the secrets service for one managed provider journal sealing lease
/// over core NATS request/reply.
///
/// Subjects are
/// `{tenant}.sealing.v1.lease.service.{id}.{STORE}.{seal|open}` for the
/// boot-pinned [`JournalLeaseStore`]. The NATS client must already be
/// connected with [`super::journal_lease_inbox_prefix`] through
/// [`trogon_nats::connect_once_with_inbox_prefix`] (or `custom_inbox_prefix`)
/// so replies are under the store's dedicated
/// `journal-primary-lease` or `journal-sender-lease` inbox suffix. Each call
/// makes a fresh ephemeral xkey, opens the grant only with the boot-pinned
/// service xkey, checks the live invalidation watermark after the reply, and
/// never caches or falls back to plaintext. Session authority is never used.
#[derive(Clone)]
pub struct JournalLeaseClient<N, C, W> {
    nats: N,
    clock: C,
    config: JournalLeaseClientConfig,
    invalidations: W,
}

impl<N, C, W> JournalLeaseClient<N, C, W>
where
    N: RequestClient,
    C: GetNow + GetElapsed + Clone + Send + Sync + 'static,
    C::Instant: Send,
    W: JournalInvalidationWatermark,
{
    pub fn new(nats: N, clock: C, config: JournalLeaseClientConfig, invalidations: W) -> Self {
        Self {
            nats,
            clock,
            config,
            invalidations,
        }
    }

    pub fn config(&self) -> &JournalLeaseClientConfig {
        &self.config
    }

    /// Exact subject this client publishes for `operation`, for matching
    /// broker grants to the same tenant, service principal, store and op.
    pub fn subject_for(&self, operation: JournalLeaseOperation) -> String {
        journal_lease_subject(
            self.config.tenant(),
            self.config.runtime_service(),
            self.config.store(),
            operation,
        )
    }

    pub fn subject_for_seal(&self) -> String {
        self.subject_for(JournalLeaseOperation::Seal)
    }

    pub fn subject_for_open(&self) -> String {
        self.subject_for(JournalLeaseOperation::Open)
    }

    /// Caller- and store-scoped `_INBOX.` prefix required for the production
    /// transport.
    ///
    /// Pass to [`trogon_nats::connect_once_with_inbox_prefix`] before using
    /// this client against a live journal lease server.
    pub fn inbox_prefix(&self) -> Result<DottedNatsToken, SubjectTokenViolationError> {
        journal_lease_inbox_prefix(self.config.tenant(), self.config.runtime_service(), self.config.store())
    }

    /// The exact journal series this client is configured for.
    pub fn series(&self) -> SeriesId {
        journal_series(self.config.tenant().as_str(), self.config.store())
    }

    async fn lease_for_seal_inner(
        &self,
        series: &SeriesId,
        units: SealingUnits,
    ) -> Result<SealLease, JournalLeaseError> {
        if !self.config.permission().allows_seal() {
            return Err(JournalLeaseError::PermissionDenied);
        }
        if units.get() != 1 {
            return Err(JournalLeaseError::UnitsNotOne);
        }
        self.require_series(series)?;
        let request = JournalLeaseRequest {
            requester_xkey: String::new(),
            operation: Some(journal_lease_request::Operation::Seal(Box::new(
                SealJournalLeaseRequest {
                    series_id: MessageField::some(DataKeySeriesId {
                        value: series.to_string(),
                    }),
                    requested_units: 1,
                },
            ))),
        };
        self.exchange(JournalLeaseOperation::Seal, request, |grant| {
            parse_seal_grant(grant, series)
        })
        .await
    }

    async fn lease_for_open_inner(
        &self,
        key_ref: &DataKeyRef,
        wraps: &ShareWraps,
    ) -> Result<OpenLease, JournalLeaseError> {
        self.require_series(key_ref.series_id())?;
        validate_wraps(wraps)?;
        let request = JournalLeaseRequest {
            requester_xkey: String::new(),
            operation: Some(journal_lease_request::Operation::Open(Box::new(JournalLeaseKey {
                key_ref: MessageField::some(trogonai_proto::sealing::v1::DataKeyRef::from(key_ref)),
                wrapped_deks: Vec::<trogonai_proto::sealing::v1::DekWrap>::from(wraps),
            }))),
        };
        self.exchange(JournalLeaseOperation::Open, request, |grant| {
            parse_open_grant(grant, key_ref, wraps)
        })
        .await
    }

    fn require_series(&self, series: &SeriesId) -> Result<(), JournalLeaseError> {
        if series != &self.series() {
            return Err(JournalLeaseError::SeriesMismatch);
        }
        Ok(())
    }

    async fn exchange<T>(
        &self,
        operation: JournalLeaseOperation,
        mut request: JournalLeaseRequest,
        parse: impl FnOnce(&JournalLeaseGrant) -> Result<T, JournalLeaseError>,
    ) -> Result<T, JournalLeaseError> {
        let series = self.series();
        let watermark = || {
            self.invalidations
                .applied_revision(&series)
                .ok_or(JournalLeaseError::WatchUnavailable)
        };
        let before = watermark()?;
        let wire = journal_lease_wire()?;
        let requester = XKey::new();
        request.requester_xkey = requester.public_key();
        let payload = request.encode_to_vec();
        if payload.len() > MAX_REQUEST_BYTES {
            return Err(JournalLeaseError::RequestTooLarge);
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
        .map_err(|_| JournalLeaseError::Timeout)?
        .map_err(|_| JournalLeaseError::Request)?;
        if reply.payload.len() > super::constants::MAX_REPLY_BYTES {
            return Err(JournalLeaseError::MalformedReply);
        }

        let reply = wire.decode_reply(&reply.payload)?;
        let outcome = reply.outcome.ok_or(JournalLeaseError::MalformedReply)?;
        let sealed = match outcome {
            sealing_lease_reply::Outcome::Refusal(failure) => {
                let reason = failure
                    .reason
                    .as_known()
                    .and_then(JournalLeaseRefusalReason::from_wire)
                    .ok_or(JournalLeaseError::MalformedReply)?;
                return Err(JournalLeaseError::Refused(reason));
            }
            sealing_lease_reply::Outcome::XkeySealedGrant(sealed) => sealed,
        };
        if !xkv1_box_framing_ok(&sealed) {
            return Err(JournalLeaseError::MalformedReply);
        }

        let opened = match open_xkv1_grant(&requester, self.config.service_xkey(), &sealed) {
            Ok(opened) => opened,
            Err(GrantBoxError::Unseal) => return Err(JournalLeaseError::Unseal),
            Err(GrantBoxError::TooLarge) => return Err(JournalLeaseError::MalformedReply),
        };
        let mut grant = wire.decode_grant(&opened)?;
        drop(opened);
        let result = (|| {
            let lifetime = grant_lifetime(&grant)?;
            if grant.stream_cutover_sequence != REQUIRED_CUTOVER_SEQUENCE {
                return Err(JournalLeaseError::UnsupportedCutover);
            }
            let value = parse(&grant)?;
            if grant.issuer_invalidation_revision < before.max(watermark()?) {
                return Err(JournalLeaseError::StaleInvalidation);
            }
            if self.clock.elapsed(sent_at) >= lifetime {
                return Err(JournalLeaseError::Expired);
            }
            Ok(value)
        })();
        scrub_grant_secrets(&mut grant);
        result
    }
}

impl<N, C, W> LeaseForSeal for JournalLeaseClient<N, C, W>
where
    N: RequestClient,
    C: GetNow + GetElapsed + Clone + Send + Sync + 'static,
    C::Instant: Send,
    W: JournalInvalidationWatermark,
{
    type Error = JournalLeaseError;

    async fn lease_for_seal(&self, series: &SeriesId, units: SealingUnits) -> Result<SealLease, Self::Error> {
        self.lease_for_seal_inner(series, units).await
    }
}

impl<N, C, W> LeaseForOpen for JournalLeaseClient<N, C, W>
where
    N: RequestClient,
    C: GetNow + GetElapsed + Clone + Send + Sync + 'static,
    C::Instant: Send,
    W: JournalInvalidationWatermark,
{
    type Error = JournalLeaseError;

    async fn lease_for_open(&self, key_ref: &DataKeyRef, wraps: &ShareWraps) -> Result<OpenLease, Self::Error> {
        self.lease_for_open_inner(key_ref, wraps).await
    }
}

fn journal_lease_wire() -> Result<&'static JournalLeaseWire, JournalLeaseError> {
    static WIRE: OnceLock<Result<JournalLeaseWire, String>> = OnceLock::new();
    match WIRE.get_or_init(|| JournalLeaseWire::new().map_err(|error| error.to_string())) {
        Ok(wire) => Ok(wire),
        Err(_) => Err(JournalLeaseError::MalformedReply),
    }
}

fn journal_series(tenant: &str, store: JournalLeaseStore) -> SeriesId {
    let tenant =
        TenantId::new(tenant).unwrap_or_else(|_| unreachable!("TenantAccount is a validated account public key"));
    let store =
        StreamName::new(store.as_str()).unwrap_or_else(|_| unreachable!("journal store tokens are valid stream names"));
    SeriesId::new(tenant, StoreName::from(store))
}

fn grant_lifetime(grant: &JournalLeaseGrant) -> Result<Duration, JournalLeaseError> {
    let lifetime = grant.lifetime.as_option().ok_or(JournalLeaseError::MalformedReply)?;
    let lifetime = Duration::try_from(lifetime.clone()).map_err(|_| JournalLeaseError::MalformedReply)?;
    grant_lifetime_secs(lifetime).ok_or(JournalLeaseError::MalformedReply)
}

fn validate_wraps(wraps: &ShareWraps) -> Result<(), JournalLeaseError> {
    if share_wraps_within_lease_bounds(wraps) {
        Ok(())
    } else {
        Err(JournalLeaseError::GrantMismatch)
    }
}

fn parse_seal_grant(grant: &JournalLeaseGrant, expected_series: &SeriesId) -> Result<SealLease, JournalLeaseError> {
    let key = grant.key.as_option().ok_or(JournalLeaseError::GrantMismatch)?;
    let key_ref = key
        .key_ref
        .as_option()
        .ok_or(JournalLeaseError::GrantMismatch)
        .and_then(|wire| DataKeyRef::try_from(wire).map_err(|_| JournalLeaseError::GrantMismatch))?;
    if key_ref.series_id() != expected_series {
        return Err(JournalLeaseError::GrantMismatch);
    }
    let wraps = ShareWraps::try_from(key.wrapped_deks.as_slice()).map_err(|_| JournalLeaseError::GrantMismatch)?;
    validate_wraps(&wraps)?;
    let journal_lease_grant::Operation::Seal(reservation) =
        grant.operation.as_ref().ok_or(JournalLeaseError::GrantMismatch)?
    else {
        return Err(JournalLeaseError::GrantMismatch);
    };
    if reservation.reserved_units != 1 {
        return Err(JournalLeaseError::GrantMismatch);
    }
    let data_key = DataKey::try_from_slice(key_ref, &grant.data_key).map_err(|_| JournalLeaseError::GrantMismatch)?;
    let naming_key =
        NamingKey::try_from_slice(&reservation.naming_key).map_err(|_| JournalLeaseError::GrantMismatch)?;
    Ok(SealLease::new(data_key, naming_key, wraps))
}

fn parse_open_grant(
    grant: &JournalLeaseGrant,
    expected_key: &DataKeyRef,
    expected_wraps: &ShareWraps,
) -> Result<OpenLease, JournalLeaseError> {
    let key = grant.key.as_option().ok_or(JournalLeaseError::GrantMismatch)?;
    let key_ref = key
        .key_ref
        .as_option()
        .ok_or(JournalLeaseError::GrantMismatch)
        .and_then(|wire| DataKeyRef::try_from(wire).map_err(|_| JournalLeaseError::GrantMismatch))?;
    if &key_ref != expected_key {
        return Err(JournalLeaseError::GrantMismatch);
    }
    let wraps = ShareWraps::try_from(key.wrapped_deks.as_slice()).map_err(|_| JournalLeaseError::GrantMismatch)?;
    if &wraps != expected_wraps {
        return Err(JournalLeaseError::GrantMismatch);
    }
    let journal_lease_grant::Operation::Open(_) = grant.operation.as_ref().ok_or(JournalLeaseError::GrantMismatch)?
    else {
        return Err(JournalLeaseError::GrantMismatch);
    };
    let data_key = DataKey::try_from_slice(key_ref, &grant.data_key).map_err(|_| JournalLeaseError::GrantMismatch)?;
    Ok(OpenLease::new(data_key, wraps))
}

fn scrub_grant_secrets(grant: &mut JournalLeaseGrant) {
    grant.data_key.zeroize();
    if let Some(journal_lease_grant::Operation::Seal(reservation)) = grant.operation.as_mut() {
        reservation.naming_key.zeroize();
    }
    grant.key = MessageField::none();
}

#[cfg(test)]
mod tests;
