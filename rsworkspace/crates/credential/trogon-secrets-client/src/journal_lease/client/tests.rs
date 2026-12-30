use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_nats::subject::ToSubject;
use async_nats::{HeaderMap, Message};
use buffa::{Message as _, MessageField};
use bytes::Bytes;
use nkeys::XKey;
use trogon_nats::RequestClient;
use trogon_sealing::{
    DataKeyRef, Generation, KekRef, LeaseForOpen, LeaseForSeal, SealingUnits, SeriesId, ShareWrap, ShareWraps,
    StoreName, StreamName, TenantId, WrappedDek, WrappingAlgorithm,
};
use trogon_std::time::MockClock;
use trogonai_proto::sealing::v1::sealing_lease_reply;
use trogonai_proto::sealing::v1::{SealLeaseReservation, SealingLeaseFailure, SealingLeaseRefusal, SealingLeaseReply};

use super::JournalLeaseClient;
use crate::ServiceXkey;
use crate::fixtures::{pinned, runtime_service, tenant};
use crate::journal_lease::{
    JournalInvalidationWatermark, JournalLeaseClientConfig, JournalLeaseError, JournalLeaseOperation,
    JournalLeasePermission, JournalLeaseRefusalReason, JournalLeaseStore, journal_lease_subject,
};
use trogonai_proto::sealing::v1::{JournalLeaseGrant, JournalLeaseKey, JournalLeaseRequest, journal_lease_grant};

/// A fixed watermark for isolated tests. A live holder needs a connected watch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FixedJournalInvalidationWatermark(u64);

impl JournalInvalidationWatermark for FixedJournalInvalidationWatermark {
    fn applied_revision(&self, _series: &SeriesId) -> Option<u64> {
        Some(self.0)
    }
}

const DATA_KEY: [u8; 32] = [7; 32];
const NAMING_KEY: [u8; 32] = [9; 32];
const WRAPPED: [u8; 4] = [1, 2, 3, 4];

#[derive(Clone)]
enum ScriptedReply {
    Grant(JournalLeaseGrant),
    Refusal(SealingLeaseRefusal),
    Raw(Bytes),
    Unreachable,
}

#[derive(Clone)]
struct FakeJournalLeaseService {
    xkey: Arc<XKey>,
    script: Arc<Mutex<VecDeque<ScriptedReply>>>,
    subjects: Arc<Mutex<Vec<String>>>,
}

impl FakeJournalLeaseService {
    fn new() -> Self {
        Self {
            xkey: Arc::new(XKey::new()),
            script: Arc::default(),
            subjects: Arc::default(),
        }
    }

    fn service_xkey(&self) -> ServiceXkey {
        pinned(&self.xkey)
    }

    fn script(&self, reply: ScriptedReply) {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push_back(reply);
    }

    fn subjects(&self) -> Vec<String> {
        self.subjects.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn next(&self) -> ScriptedReply {
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or(ScriptedReply::Unreachable)
    }
}

impl RequestClient for FakeJournalLeaseService {
    type RequestError = std::io::Error;

    async fn request_with_headers<S: ToSubject + Send>(
        &self,
        subject: S,
        _headers: HeaderMap,
        payload: Bytes,
    ) -> Result<Message, Self::RequestError> {
        let subject = subject.to_subject().to_string();
        self.subjects
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(subject.clone());
        let request = JournalLeaseRequest::decode_from_slice(&payload)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        let recipient = XKey::from_public_key(&request.requester_xkey)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        let body = match self.next() {
            ScriptedReply::Grant(grant) => {
                let sealed = self
                    .xkey
                    .seal(&grant.encode_to_vec(), &recipient)
                    .map_err(|error| std::io::Error::other(error.to_string()))?;
                SealingLeaseReply {
                    outcome: Some(sealing_lease_reply::Outcome::XkeySealedGrant(sealed)),
                }
                .encode_to_vec()
            }
            ScriptedReply::Refusal(reason) => SealingLeaseReply {
                outcome: Some(sealing_lease_reply::Outcome::Refusal(Box::new(SealingLeaseFailure {
                    reason: reason.into(),
                }))),
            }
            .encode_to_vec(),
            ScriptedReply::Raw(raw) => raw.to_vec(),
            ScriptedReply::Unreachable => {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "unreachable",
                ));
            }
        };
        Ok(Message {
            subject: subject.into(),
            reply: None,
            payload: body.into(),
            headers: None,
            length: 0,
            status: None,
            description: None,
        })
    }

    async fn request_with_headers_and_timeout<S: ToSubject + Send>(
        &self,
        subject: S,
        headers: HeaderMap,
        payload: Bytes,
        _timeout: Duration,
    ) -> Result<Message, Self::RequestError> {
        self.request_with_headers(subject, headers, payload).await
    }
}

fn writer_client(
    fake: &FakeJournalLeaseService,
    store: JournalLeaseStore,
    watermark: u64,
) -> JournalLeaseClient<FakeJournalLeaseService, MockClock, FixedJournalInvalidationWatermark> {
    client(fake, store, JournalLeasePermission::Writer, watermark)
}

fn client(
    fake: &FakeJournalLeaseService,
    store: JournalLeaseStore,
    permission: JournalLeasePermission,
    watermark: u64,
) -> JournalLeaseClient<FakeJournalLeaseService, MockClock, FixedJournalInvalidationWatermark> {
    let config = JournalLeaseClientConfig::new(tenant(), runtime_service(), store, permission, fake.service_xkey());
    JournalLeaseClient::new(
        fake.clone(),
        MockClock::new(),
        config,
        FixedJournalInvalidationWatermark(watermark),
    )
}

fn wraps() -> ShareWraps {
    ShareWraps::new(vec![ShareWrap::new(
        KekRef::new("platform-key").unwrap(),
        WrappingAlgorithm::EnvelopeWrappingV1,
        WrappedDek::new(WRAPPED.to_vec()).unwrap(),
    )])
    .unwrap()
}

fn key_ref_for(
    client: &JournalLeaseClient<FakeJournalLeaseService, MockClock, FixedJournalInvalidationWatermark>,
) -> DataKeyRef {
    DataKeyRef::new(client.series(), Generation::new(3).unwrap())
}

fn foreign_series(tenant: &str, store: &str) -> SeriesId {
    let tenant = TenantId::new(tenant).unwrap();
    let store = StreamName::new(store).unwrap();
    SeriesId::new(tenant, StoreName::from(store))
}

fn seal_grant_for(
    client: &JournalLeaseClient<FakeJournalLeaseService, MockClock, FixedJournalInvalidationWatermark>,
    revision: u64,
) -> JournalLeaseGrant {
    let key_ref = key_ref_for(client);
    JournalLeaseGrant {
        key: MessageField::some(JournalLeaseKey {
            key_ref: MessageField::some((&key_ref).into()),
            wrapped_deks: Vec::from(&wraps()),
        }),
        data_key: DATA_KEY.to_vec(),
        lifetime: MessageField::some(wire_duration(60)),
        issuer_invalidation_revision: revision,
        stream_cutover_sequence: 0,
        operation: Some(journal_lease_grant::Operation::Seal(Box::new(SealLeaseReservation {
            naming_key: NAMING_KEY.to_vec(),
            reserved_units: 1,
        }))),
    }
}

fn open_grant_for(
    client: &JournalLeaseClient<FakeJournalLeaseService, MockClock, FixedJournalInvalidationWatermark>,
    revision: u64,
) -> JournalLeaseGrant {
    let key_ref = key_ref_for(client);
    JournalLeaseGrant {
        key: MessageField::some(JournalLeaseKey {
            key_ref: MessageField::some((&key_ref).into()),
            wrapped_deks: Vec::from(&wraps()),
        }),
        data_key: DATA_KEY.to_vec(),
        lifetime: MessageField::some(wire_duration(54)),
        issuer_invalidation_revision: revision,
        stream_cutover_sequence: 0,
        operation: Some(journal_lease_grant::Operation::Open(Box::default())),
    }
}

fn wire_duration(seconds: i64) -> buffa_types::google::protobuf::Duration {
    buffa_types::google::protobuf::Duration {
        seconds,
        nanos: 0,
        ..Default::default()
    }
}

#[test]
fn subject_helpers_match_exact_broker_grant_shape_for_each_store() {
    let tenant = tenant();
    let service = runtime_service();
    for store in [
        JournalLeaseStore::PrimaryCompletions,
        JournalLeaseStore::SenderRecoveries,
    ] {
        assert_eq!(
            journal_lease_subject(&tenant, &service, store, JournalLeaseOperation::Seal),
            format!("{tenant}.sealing.v1.lease.{service}.{store}.seal")
        );
        assert_eq!(
            journal_lease_subject(&tenant, &service, store, JournalLeaseOperation::Open),
            format!("{tenant}.sealing.v1.lease.{service}.{store}.open")
        );
    }
}

#[tokio::test]
async fn positive_xkey_seal_opens_with_pinned_service_sender_for_primary() {
    let fake = FakeJournalLeaseService::new();
    let client = writer_client(&fake, JournalLeaseStore::PrimaryCompletions, 0);
    fake.script(ScriptedReply::Grant(seal_grant_for(&client, 0)));

    let lease = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap();

    assert_eq!(lease.key_ref().series_id(), &client.series());
    assert!(client.series().to_string().ends_with(".PROVIDER_PRIMARY_COMPLETIONS"));
    assert_eq!(lease.data_key.expose_secret(), &DATA_KEY);
    assert_eq!(lease.naming_key.expose_secret(), &NAMING_KEY);
    assert_eq!(fake.subjects(), vec![client.subject_for_seal()]);
}

#[tokio::test]
async fn positive_xkey_open_matches_request_key_and_wraps_for_sender_recoveries() {
    let fake = FakeJournalLeaseService::new();
    let client = writer_client(&fake, JournalLeaseStore::SenderRecoveries, 0);
    let key = key_ref_for(&client);
    let wraps = wraps();
    fake.script(ScriptedReply::Grant(open_grant_for(&client, 0)));

    let lease = client.lease_for_open(&key, &wraps).await.unwrap();

    assert_eq!(lease.key_ref(), &key);
    assert_eq!(&lease.wraps, &wraps);
    assert!(client.series().to_string().ends_with(".PROVIDER_SENDER_RECOVERIES"));
    assert_eq!(fake.subjects(), vec![client.subject_for_open()]);
}

#[tokio::test]
async fn rejects_foreign_journal_store_series_before_send() {
    let fake = FakeJournalLeaseService::new();
    let client = writer_client(&fake, JournalLeaseStore::PrimaryCompletions, 0);
    let foreign = foreign_series(client.config().tenant().as_str(), "PROVIDER_SENDER_RECOVERIES");

    let refused = client
        .lease_for_seal(&foreign, SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, JournalLeaseError::SeriesMismatch));
    assert!(fake.subjects().is_empty());
}

#[tokio::test]
async fn rejects_session_events_series_before_send() {
    let fake = FakeJournalLeaseService::new();
    let client = writer_client(&fake, JournalLeaseStore::SenderRecoveries, 0);
    let foreign = foreign_series(client.config().tenant().as_str(), "SESSION_EVENTS");

    let refused = client
        .lease_for_seal(&foreign, SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, JournalLeaseError::SeriesMismatch));
    assert!(fake.subjects().is_empty());
}

#[tokio::test]
async fn rejects_grant_series_that_does_not_match_pinned_store() {
    let fake = FakeJournalLeaseService::new();
    let primary = writer_client(&fake, JournalLeaseStore::PrimaryCompletions, 0);
    let sender = writer_client(&fake, JournalLeaseStore::SenderRecoveries, 0);
    // Seal grant for the other journal store.
    fake.script(ScriptedReply::Grant(seal_grant_for(&sender, 0)));

    let refused = primary
        .lease_for_seal(&primary.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, JournalLeaseError::GrantMismatch));
}

#[tokio::test]
async fn refuses_malformed_reply_bytes() {
    let fake = FakeJournalLeaseService::new();
    let client = writer_client(&fake, JournalLeaseStore::PrimaryCompletions, 0);
    fake.script(ScriptedReply::Raw(Bytes::from_static(&[0xff, 0xff, 0xff])));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, JournalLeaseError::MalformedReply));
}

#[tokio::test]
async fn refuses_grant_that_does_not_match_the_request_arm() {
    let fake = FakeJournalLeaseService::new();
    let client = writer_client(&fake, JournalLeaseStore::PrimaryCompletions, 0);
    fake.script(ScriptedReply::Grant(open_grant_for(&client, 0)));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, JournalLeaseError::GrantMismatch));
}

#[tokio::test]
async fn open_only_permission_refuses_seal() {
    let fake = FakeJournalLeaseService::new();
    let client = client(
        &fake,
        JournalLeaseStore::PrimaryCompletions,
        JournalLeasePermission::OpenOnly,
        0,
    );

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, JournalLeaseError::PermissionDenied));
    assert!(fake.subjects().is_empty());
}

#[tokio::test]
async fn reads_a_reported_refusal() {
    let fake = FakeJournalLeaseService::new();
    let client = writer_client(&fake, JournalLeaseStore::SenderRecoveries, 0);
    fake.script(ScriptedReply::Refusal(
        SealingLeaseRefusal::SEALING_LEASE_REFUSAL_NOT_GRANTED,
    ));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(
        refused,
        JournalLeaseError::Refused(JournalLeaseRefusalReason::NotGranted)
    ));
}

#[test]
fn inbox_prefix_is_caller_and_store_scoped_under_inbox() {
    let fake = FakeJournalLeaseService::new();
    let client = writer_client(&fake, JournalLeaseStore::PrimaryCompletions, 0);
    let prefix = client.inbox_prefix().unwrap();
    let tenant = client.config().tenant();
    let service = client.config().runtime_service();
    assert_eq!(
        prefix.as_str(),
        format!("_INBOX.{tenant}.{service}.journal-primary-lease")
    );
    assert_ne!(prefix.as_str(), format!("_INBOX.{tenant}.{service}.session-lease"));
    assert!(prefix.as_str().len() <= 128);
}
