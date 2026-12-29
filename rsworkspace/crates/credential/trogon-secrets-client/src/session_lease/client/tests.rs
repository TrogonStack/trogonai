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
    DataKeyRef, Generation, KekRef, LeaseForOpen, LeaseForSeal, SealingUnits, ShareWrap, ShareWraps, WrappedDek,
    WrappingAlgorithm,
};
use trogon_std::time::MockClock;
use trogonai_proto::sealing::v1::sealing_lease_reply;
use trogonai_proto::sealing::v1::session_lease_grant;
use trogonai_proto::sealing::v1::{
    SealLeaseReservation, SealingLeaseFailure, SealingLeaseRefusal, SealingLeaseReply, SessionLeaseGrant,
    SessionLeaseKey, SessionLeaseRequest,
};

use super::SessionLeaseClient;
use crate::ServiceXkey;
use crate::fixtures::{pinned, runtime_service, tenant};
use crate::session_lease::{
    SessionInvalidationWatermark, SessionLeaseClientConfig, SessionLeaseError, SessionLeaseOperation,
    SessionLeasePermission, SessionLeaseRefusalReason, session_lease_subject,
};

/// A fixed watermark for isolated tests. A live holder needs a connected watch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct FixedSessionInvalidationWatermark(u64);

impl SessionInvalidationWatermark for FixedSessionInvalidationWatermark {
    fn applied_revision(&self, _series: &trogon_sealing::SeriesId) -> Option<u64> {
        Some(self.0)
    }
}

const DATA_KEY: [u8; 32] = [7; 32];
const NAMING_KEY: [u8; 32] = [9; 32];
const WRAPPED: [u8; 4] = [1, 2, 3, 4];

#[derive(Clone)]
enum ScriptedReply {
    Grant(SessionLeaseGrant),
    Refusal(SealingLeaseRefusal),
    Raw(Bytes),
    Unreachable,
}

#[derive(Clone)]
struct FakeSessionLeaseService {
    xkey: Arc<XKey>,
    script: Arc<Mutex<VecDeque<ScriptedReply>>>,
    subjects: Arc<Mutex<Vec<String>>>,
}

impl FakeSessionLeaseService {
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

impl RequestClient for FakeSessionLeaseService {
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
        let request = SessionLeaseRequest::decode_from_slice(&payload)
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
    fake: &FakeSessionLeaseService,
    watermark: u64,
) -> SessionLeaseClient<FakeSessionLeaseService, MockClock, FixedSessionInvalidationWatermark> {
    client(fake, SessionLeasePermission::Writer, watermark)
}

fn client(
    fake: &FakeSessionLeaseService,
    permission: SessionLeasePermission,
    watermark: u64,
) -> SessionLeaseClient<FakeSessionLeaseService, MockClock, FixedSessionInvalidationWatermark> {
    let config = SessionLeaseClientConfig::new(tenant(), runtime_service(), permission, fake.service_xkey());
    SessionLeaseClient::new(
        fake.clone(),
        MockClock::new(),
        config,
        FixedSessionInvalidationWatermark(watermark),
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
    client: &SessionLeaseClient<FakeSessionLeaseService, MockClock, FixedSessionInvalidationWatermark>,
) -> DataKeyRef {
    DataKeyRef::new(client.series(), Generation::new(3).unwrap())
}

fn seal_grant_for(
    client: &SessionLeaseClient<FakeSessionLeaseService, MockClock, FixedSessionInvalidationWatermark>,
    revision: u64,
) -> SessionLeaseGrant {
    let key_ref = key_ref_for(client);
    SessionLeaseGrant {
        key: MessageField::some(SessionLeaseKey {
            key_ref: MessageField::some((&key_ref).into()),
            wrapped_deks: Vec::from(&wraps()),
        }),
        data_key: DATA_KEY.to_vec(),
        lifetime: MessageField::some(wire_duration(60)),
        issuer_invalidation_revision: revision,
        stream_cutover_sequence: 0,
        operation: Some(session_lease_grant::Operation::Seal(Box::new(SealLeaseReservation {
            naming_key: NAMING_KEY.to_vec(),
            reserved_units: 1,
        }))),
    }
}

fn open_grant_for(
    client: &SessionLeaseClient<FakeSessionLeaseService, MockClock, FixedSessionInvalidationWatermark>,
    revision: u64,
) -> SessionLeaseGrant {
    let key_ref = key_ref_for(client);
    SessionLeaseGrant {
        key: MessageField::some(SessionLeaseKey {
            key_ref: MessageField::some((&key_ref).into()),
            wrapped_deks: Vec::from(&wraps()),
        }),
        data_key: DATA_KEY.to_vec(),
        lifetime: MessageField::some(wire_duration(54)),
        issuer_invalidation_revision: revision,
        stream_cutover_sequence: 0,
        operation: Some(session_lease_grant::Operation::Open(Box::default())),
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
fn subject_helpers_match_exact_broker_grant_shape() {
    let tenant = tenant();
    let service = runtime_service();
    assert_eq!(
        session_lease_subject(&tenant, &service, SessionLeaseOperation::Seal),
        format!("{tenant}.sealing.v1.lease.{service}.SESSION_EVENTS.seal")
    );
    assert_eq!(
        session_lease_subject(&tenant, &service, SessionLeaseOperation::Open),
        format!("{tenant}.sealing.v1.lease.{service}.SESSION_EVENTS.open")
    );
}

#[tokio::test]
async fn positive_xkey_seal_opens_with_pinned_service_sender() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    fake.script(ScriptedReply::Grant(seal_grant_for(&client, 0)));

    let lease = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap();

    assert_eq!(lease.key_ref().series_id(), &client.series());
    assert_eq!(lease.data_key.expose_secret(), &DATA_KEY);
    assert_eq!(lease.naming_key.expose_secret(), &NAMING_KEY);
    assert_eq!(fake.subjects(), vec![client.subject_for_seal()]);
}

#[tokio::test]
async fn positive_xkey_open_matches_request_key_and_wraps() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    let key = key_ref_for(&client);
    let wraps = wraps();
    fake.script(ScriptedReply::Grant(open_grant_for(&client, 0)));

    let lease = client.lease_for_open(&key, &wraps).await.unwrap();

    assert_eq!(lease.key_ref(), &key);
    assert_eq!(&lease.wraps, &wraps);
    assert_eq!(fake.subjects(), vec![client.subject_for_open()]);
}

#[tokio::test]
async fn refuses_malformed_reply_bytes() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    fake.script(ScriptedReply::Raw(Bytes::from_static(&[0xff, 0xff, 0xff])));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, SessionLeaseError::MalformedReply));
}

#[tokio::test]
async fn refuses_reply_with_unknown_field_before_decode() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    // Field 15, varint 1: unknown singular on SealingLeaseReply.
    fake.script(ScriptedReply::Raw(Bytes::from_static(&[0x78, 0x01])));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, SessionLeaseError::MalformedReply));
}

#[tokio::test]
async fn refuses_grant_that_does_not_match_the_request() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    // Seal request, open grant arm.
    fake.script(ScriptedReply::Grant(open_grant_for(&client, 0)));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, SessionLeaseError::GrantMismatch));
}

#[tokio::test]
async fn refuses_stale_invalidation_revision_after_reply() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 10);
    fake.script(ScriptedReply::Grant(seal_grant_for(&client, 9)));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, SessionLeaseError::StaleInvalidation));
}

#[tokio::test]
async fn open_only_permission_refuses_seal() {
    let fake = FakeSessionLeaseService::new();
    let client = client(&fake, SessionLeasePermission::OpenOnly, 0);

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, SessionLeaseError::PermissionDenied));
    assert!(fake.subjects().is_empty());
}

#[tokio::test]
async fn reads_a_reported_refusal() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    fake.script(ScriptedReply::Refusal(
        SealingLeaseRefusal::SEALING_LEASE_REFUSAL_NOT_GRANTED,
    ));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(
        refused,
        SessionLeaseError::Refused(SessionLeaseRefusalReason::NotGranted)
    ));
}

#[tokio::test]
async fn wrong_pinned_service_xkey_never_opens() {
    let fake = FakeSessionLeaseService::new();
    let impostor = pinned(&XKey::new());
    let config = SessionLeaseClientConfig::new(tenant(), runtime_service(), SessionLeasePermission::Writer, impostor);
    let client = SessionLeaseClient::new(
        fake.clone(),
        MockClock::new(),
        config,
        FixedSessionInvalidationWatermark(0),
    );
    fake.script(ScriptedReply::Grant(seal_grant_for(&client, 0)));

    let refused = client
        .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
        .await
        .unwrap_err();

    assert!(matches!(refused, SessionLeaseError::Unseal));
}

#[test]
fn subject_for_helpers_are_operation_specific() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    assert!(client.subject_for_seal().ends_with(".SESSION_EVENTS.seal"));
    assert!(client.subject_for_open().ends_with(".SESSION_EVENTS.open"));
    assert_ne!(client.subject_for_seal(), client.subject_for_open());
}

#[test]
fn inbox_prefix_is_caller_scoped_under_inbox_for_production_transport() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    let prefix = client.inbox_prefix().unwrap();
    let tenant = client.config().tenant();
    let service = client.config().runtime_service();
    assert_eq!(prefix.as_str(), format!("_INBOX.{tenant}.{service}.session-lease"));
    assert_eq!(client.config().inbox_prefix().unwrap().as_str(), prefix.as_str());
}

#[tokio::test]
async fn watch_must_be_connected_before_send_and_after_receipt() {
    use std::sync::atomic::{AtomicBool, Ordering};
    struct Watch(AtomicBool);
    impl crate::SessionInvalidationWatermark for Watch {
        fn applied_revision(&self, _: &trogon_sealing::SeriesId) -> Option<u64> {
            self.0.swap(false, Ordering::SeqCst).then_some(0)
        }
    }
    for connected in [false, true] {
        let fake = FakeSessionLeaseService::new();
        let source = writer_client(&fake, 0);
        fake.script(ScriptedReply::Grant(seal_grant_for(&source, 0)));
        let client = SessionLeaseClient::new(
            fake.clone(),
            MockClock::new(),
            source.config().clone(),
            Watch(AtomicBool::new(connected)),
        );
        assert!(matches!(
            client
                .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
                .await,
            Err(SessionLeaseError::WatchUnavailable)
        ));
        assert_eq!(fake.subjects().len(), usize::from(connected));
    }
}

#[tokio::test]
async fn rejects_bad_lifetime_cutover_and_wraps_inside_authenticated_grant() {
    let fake = FakeSessionLeaseService::new();
    let client = writer_client(&fake, 0);
    let good = seal_grant_for(&client, 0);
    let mut duplicate = good.clone();
    let key = duplicate.key.as_option_mut().unwrap();
    key.wrapped_deks.push(key.wrapped_deks[0].clone());
    let mut oversized = good.clone();
    oversized.key.as_option_mut().unwrap().wrapped_deks[0].wrapped_dek = vec![1; 65_537];
    let mut invalid = good.clone();
    invalid.lifetime = MessageField::some(wire_duration(61));
    let mut cutover = good;
    cutover.stream_cutover_sequence = 1;
    for grant in [duplicate, oversized, invalid, cutover] {
        fake.script(ScriptedReply::Grant(grant));
        assert!(matches!(
            client
                .lease_for_seal(&client.series(), SealingUnits::new(1).unwrap())
                .await,
            Err(SessionLeaseError::MalformedReply
                | SessionLeaseError::GrantMismatch
                | SessionLeaseError::UnsupportedCutover)
        ));
    }
}
