use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_nats::jetstream::stream::RetentionPolicy;
use async_nats::jetstream::{self, kv};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::status_codec::decode_reply;
use grpc_nats_micro::{ContentType, answer};
use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use trogon_credential_domain::RuntimeServiceId;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_std::time::FixedEpochClock;
use trogon_std::{EpochClock, SecretString};
use trogonai_base_proto::trogon::nats::micro::v1alpha1::{ContentType as ProtoContentType, ServiceOptions};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, ProjectResourceParent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_secrets_exchange_proto::v1alpha1::{
    ConsumeTransactionCapsuleRequest, ConsumeTransactionCapsuleResponse, OpenTransactionCapsuleRequest,
    OpenTransactionCapsuleResponse, RequesterXkey as WireRequesterXkey, consume_transaction_capsule_response,
    open_transaction_capsule_response,
};

use super::*;
use crate::authorization_code_custody::{CapsuleCustodyConsumer, PkceCapsuleConsumer};
use crate::{RequesterXkey, TenantAccount, XkeySealer};

const NOW_SECS: u64 = 1_800_000_000;
const PROJECT: &str = "project-7";
const ATTEMPT: &str = "attempt-3";

#[derive(Clone, Default)]
struct MemoryStore {
    state: Arc<Mutex<MemoryState>>,
}

#[derive(Default)]
struct MemoryState {
    revision: u64,
    entries: HashMap<String, (u64, Vec<u8>)>,
}

impl MemoryStore {
    fn entry(&self, capsule_ref: &str) -> Option<(u64, Vec<u8>)> {
        self.state.lock().unwrap().entries.get(capsule_ref).cloned()
    }
}

impl CapsuleStore for MemoryStore {
    async fn create(&self, capsule_ref: &str, sealed: &SealedCapsule) -> Result<(), CapsuleStoreError> {
        let mut state = self.state.lock().unwrap();
        if state.entries.contains_key(capsule_ref) {
            return Err(CapsuleStoreError::AlreadyExists);
        }
        state.revision += 1;
        let revision = state.revision;
        state
            .entries
            .insert(capsule_ref.to_owned(), (revision, sealed.as_bytes().to_vec()));
        Ok(())
    }

    async fn read(&self, capsule_ref: &str) -> Result<Option<StoredCapsule>, CapsuleStoreError> {
        Ok(self.entry(capsule_ref).map(|(revision, sealed)| {
            StoredCapsule::new(revision, SealedCapsule::new(sealed).expect("stored sealed capsule"))
        }))
    }

    async fn delete_if_revision(&self, capsule_ref: &str, revision: u64) -> Result<bool, CapsuleStoreError> {
        let mut state = self.state.lock().unwrap();
        match state.entries.get(capsule_ref) {
            Some((current, _)) if *current == revision => {
                state.entries.remove(capsule_ref);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

#[derive(Clone)]
struct AdmitRegistered {
    registered: RequesterXkey,
}

impl CapsuleAdmission for AdmitRegistered {
    async fn admit_open(&self, _caller: &CapsuleCaller, _scope: &CapsuleScope) -> Result<(), CapsuleAdmissionError> {
        Ok(())
    }

    async fn admit_consume(
        &self,
        _caller: &CapsuleCaller,
        _scope: &CapsuleScope,
        presented_xkey: &RequesterXkey,
    ) -> Result<AdmittedCapsuleRecipient, CapsuleAdmissionError> {
        if presented_xkey == &self.registered {
            Ok(AdmittedCapsuleRecipient::new(self.registered.clone()))
        } else {
            Err(CapsuleAdmissionError::Denied)
        }
    }
}

fn registration_for(
    tenant: &TenantAccount,
    connections: &str,
    broker: &str,
    broker_xkey: &RequesterXkey,
) -> CapsuleServiceRegistration {
    CapsuleServiceRegistration::new(
        tenant.clone(),
        RuntimeServiceId::new(connections).expect("connections service"),
        RuntimeServiceId::new(broker).expect("broker service"),
        broker_xkey.clone(),
    )
}

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account")
}

fn caller_for(tenant: &TenantAccount, service: &str) -> CapsuleCaller {
    let open = format!(
        "{}.secrets.v1.service.{service}.SecretExchangeService.OpenTransactionCapsule",
        tenant.as_str()
    );
    let consume = format!(
        "{}.secrets.v1.service.{service}.SecretExchangeService.ConsumeTransactionCapsule",
        tenant.as_str()
    );
    assert_eq!(
        CapsuleCaller::from_open_subject(&open).expect("open caller"),
        CapsuleCaller::from_consume_subject(&consume).expect("consume caller")
    );
    CapsuleCaller::from_consume_subject(&consume).expect("consume caller")
}

fn scope_for(tenant: &TenantAccount, attempt: &str) -> CapsuleScope {
    CapsuleScope::new(tenant.clone(), PROJECT, attempt).expect("scope")
}

fn seed() -> SecretString {
    SecretString::new(XKey::new().seed().expect("xkey seed")).expect("secret seed")
}

fn cipher() -> CapsuleCipher {
    CapsuleCipher::from_service_seed(&seed()).expect("cipher")
}

fn recipient() -> (XKey, RequesterXkey) {
    let key = XKey::new();
    let requester = RequesterXkey::parse(&key.public_key()).expect("requester xkey");
    (key, requester)
}

fn custody<S: CapsuleStore>(
    store: S,
    registered: RequesterXkey,
    clock: FixedEpochClock,
) -> CapsuleCustody<S, AdmitRegistered, XkeySealer, FixedEpochClock> {
    custody_with_seed(store, registered, clock, &seed())
}

fn custody_with_seed<S: CapsuleStore>(
    store: S,
    registered: RequesterXkey,
    clock: FixedEpochClock,
    seed: &SecretString,
) -> CapsuleCustody<S, AdmitRegistered, XkeySealer, FixedEpochClock> {
    CapsuleCustody::new(
        store,
        AdmitRegistered { registered },
        CapsuleCipher::from_service_seed(seed).expect("cipher"),
        XkeySealer::from_seed(seed).expect("sealer"),
        clock,
    )
}

fn open_request(scope: CapsuleScope, now: SystemTime, lifetime: Duration) -> CapsuleOpenRequest {
    CapsuleOpenRequest::new(scope, now + lifetime)
}

fn consume_request(capsule_ref: &str, scope: CapsuleScope, xkey: &RequesterXkey) -> CapsuleConsumeRequest {
    CapsuleConsumeRequest::new(capsule_ref, scope, xkey.clone()).expect("consume request")
}

#[test]
fn a_capsule_caller_must_name_the_verb_and_a_service_principal() {
    let tenant = tenant();
    let open = format!(
        "{}.secrets.v1.service.connections.SecretExchangeService.OpenTransactionCapsule",
        tenant.as_str()
    );
    let consume = format!(
        "{}.secrets.v1.service.broker.SecretExchangeService.ConsumeTransactionCapsule",
        tenant.as_str()
    );
    assert!(CapsuleCaller::from_open_subject(&open).is_ok());
    assert!(CapsuleCaller::from_consume_subject(&consume).is_ok());
    assert!(CapsuleCaller::from_open_subject(&consume).is_err());
    assert!(CapsuleCaller::from_consume_subject(&open).is_err());
    assert!(CapsuleCaller::from_open_subject(&open.replace(".service.", ".agent.")).is_err());
    assert!(CapsuleCaller::from_open_subject(&open.replace(tenant.as_str(), "not-a-tenant")).is_err());
    assert!(CapsuleCaller::from_open_subject(&format!("{open}.extra")).is_err());
    assert!(
        CapsuleCaller::from_open_subject(&open.replace("SecretExchangeService", "CredentialBrokerService")).is_err()
    );
    assert!(CapsuleCaller::from_open_subject(&open.replace("secrets.v1", "secrets-broker.v1")).is_err());
}

#[test]
fn a_registered_service_caller_matches_the_subject_caller() {
    let tenant = tenant();
    let service = RuntimeServiceId::new("broker").expect("service");
    assert_eq!(
        CapsuleCaller::from_registered_service(tenant.clone(), service),
        caller_for(&tenant, "broker")
    );
}

fn attempt_ref(attempt: &str) -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: attempt.to_owned(),
        }),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: PROJECT.to_owned(),
            }),
        }),
    }
}

fn protobuf_only() -> ServiceOptions {
    ServiceOptions {
        content_type: ProtoContentType::CONTENT_TYPE_PROTOBUF.into(),
        ..Default::default()
    }
}

#[tokio::test]
async fn protected_capsule_routes_keep_the_consume_on_the_callers_inbox() {
    let (nats, store) = nats_store().await;
    let tenant = tenant();
    let (recipient, registered) = recipient();
    let service_seed = seed();
    let sender = XKey::from_seed(service_seed.as_str()).expect("sender");
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let custody = custody_with_seed(store, registered, clock.clone(), &service_seed);
    let server = CapsuleServer::bind(nats.client().await, custody, crate::AdmissionLimit::default())
        .await
        .expect("bind capsule routes");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let running = tokio::spawn(server.run(shutdown.clone()));
    let connections = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.connections"))
        .connect(nats.address())
        .await
        .expect("connections client");
    let broker = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.broker"))
        .connect(nats.address())
        .await
        .expect("broker client");
    let open = OpenTransactionCapsuleRequest {
        attempt_ref: MessageField::some(attempt_ref(ATTEMPT)),
        expires_at: MessageField::some(Timestamp::from(clock.system_time() + Duration::from_secs(60))),
    };
    let reply = connections
        .request(
            format!("{tenant}.secrets.v1.service.connections.SecretExchangeService.OpenTransactionCapsule"),
            open.encode_to_vec().into(),
        )
        .await
        .expect("open reply");
    let opened: OpenTransactionCapsuleResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("open response");
    let Some(open_transaction_capsule_response::Result::Capsule(capsule)) = opened.result else {
        panic!("the connections service did not receive a capsule");
    };

    let consume_subject = format!("{tenant}.secrets.v1.service.broker.SecretExchangeService.ConsumeTransactionCapsule");
    let consume = ConsumeTransactionCapsuleRequest {
        attempt_ref: MessageField::some(attempt_ref(ATTEMPT)),
        capsule_ref: capsule.capsule_ref,
        requester_xkey: MessageField::some(WireRequesterXkey {
            public_key: recipient.public_key(),
        }),
    };
    let payload: bytes::Bytes = consume.encode_to_vec().into();
    let wrong_inbox = async_nats::ConnectOptions::new()
        .request_timeout(Some(Duration::from_millis(200)))
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.other"))
        .connect(nats.address())
        .await
        .expect("client with unrelated inbox");
    let wrong_reply = wrong_inbox
        .request(consume_subject.clone(), payload.clone())
        .await
        .expect_err("the unrelated inbox received a reply");
    assert_eq!(wrong_reply.kind(), async_nats::RequestErrorKind::TimedOut);

    let reply = broker
        .request(consume_subject.clone(), payload.clone())
        .await
        .expect("consume reply");
    let consumed: ConsumeTransactionCapsuleResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("consume response");
    let Some(consume_transaction_capsule_response::Result::Consumed(consumed)) = consumed.result else {
        panic!("the broker did not receive the verifier");
    };
    let verifier = zeroize::Zeroizing::new(
        recipient
            .open(&consumed.xkey_sealed_verifier, &sender)
            .expect("open verifier"),
    );
    assert_eq!(
        capsule.code_challenge,
        URL_SAFE_NO_PAD.encode(Sha256::digest(&*verifier))
    );

    let reply = broker.request(consume_subject, payload).await.expect("replay reply");
    let replay: ConsumeTransactionCapsuleResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("replay response");
    assert!(matches!(
        replay.result,
        Some(consume_transaction_capsule_response::Result::Failure(_))
    ));
    shutdown.cancel();
    running.await.expect("capsule server task").expect("clean shutdown");
}

#[tokio::test]
async fn authorization_code_exchange_can_own_the_capsule_consumer() {
    let (nats, store) = nats_store().await;
    let tenant = tenant();
    let (recipient, registered) = recipient();
    let service_seed = seed();
    let sender = XKey::from_seed(service_seed.as_str()).expect("sender");
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let custody = custody_with_seed(store, registered.clone(), clock.clone(), &service_seed);
    let server = CapsuleServer::bind(nats.client().await, custody, crate::AdmissionLimit::default())
        .await
        .expect("bind capsule routes");
    let consumer = CapsuleCustodyConsumer::new(server.shared_custody(), caller_for(&tenant, "broker"), registered);
    let shutdown = tokio_util::sync::CancellationToken::new();
    let running = tokio::spawn(server.run(shutdown.clone()));
    let connections = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.service.connections"))
        .connect(nats.address())
        .await
        .expect("connections client");
    let open = OpenTransactionCapsuleRequest {
        attempt_ref: MessageField::some(attempt_ref(ATTEMPT)),
        expires_at: MessageField::some(Timestamp::from(clock.system_time() + Duration::from_secs(60))),
    };
    let reply = connections
        .request(
            format!("{tenant}.secrets.v1.service.connections.SecretExchangeService.OpenTransactionCapsule"),
            open.encode_to_vec().into(),
        )
        .await
        .expect("open reply");
    let opened: OpenTransactionCapsuleResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("open response");
    let Some(open_transaction_capsule_response::Result::Capsule(capsule)) = opened.result else {
        panic!("the connections service did not receive a capsule");
    };
    let capsule_ref = capsule.capsule_ref.into_option().expect("capsule reference");
    let challenge = capsule.code_challenge;
    let scope = scope_for(&tenant, ATTEMPT);

    tokio::spawn(async move {
        let sealed = consumer
            .consume(&capsule_ref, scope.clone())
            .await
            .expect("consume capsule");
        let verifier = zeroize::Zeroizing::new(recipient.open(sealed.as_bytes(), &sender).expect("open verifier"));
        assert_eq!(challenge, URL_SAFE_NO_PAD.encode(Sha256::digest(&*verifier)));
        assert!(consumer.consume(&capsule_ref, scope).await.is_err());
    })
    .await
    .expect("exchange task");
    shutdown.cancel();
    running.await.expect("capsule server task").expect("clean shutdown");
}

#[test]
fn a_record_round_trips_and_redacts_its_verifier() {
    let record = super::record::CapsuleRecord {
        capsule_ref: "a".repeat(43),
        tenant: "tenant".to_owned(),
        project: PROJECT.to_owned(),
        attempt: ATTEMPT.to_owned(),
        expires_at: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        verifier: zeroize::Zeroizing::new("verifier-that-must-not-appear".to_owned()),
    };
    let decoded = super::record::CapsuleRecord::decode(record.encode().as_slice()).expect("decode");
    assert_eq!(decoded.capsule_ref, record.capsule_ref);
    assert_eq!(decoded.tenant, record.tenant);
    assert_eq!(decoded.project, record.project);
    assert_eq!(decoded.attempt, record.attempt);
    assert_eq!(decoded.expires_at, record.expires_at);
    assert_eq!(decoded.verifier.as_str(), record.verifier.as_str());
    assert!(!format!("{record:?}").contains(record.verifier.as_str()));
}

#[test]
fn a_record_with_trailing_bytes_is_refused() {
    let record = super::record::CapsuleRecord {
        capsule_ref: "a".repeat(43),
        tenant: "tenant".to_owned(),
        project: PROJECT.to_owned(),
        attempt: ATTEMPT.to_owned(),
        expires_at: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        verifier: zeroize::Zeroizing::new("verifier".to_owned()),
    };
    let mut encoded = record.encode().to_vec();
    encoded.push(0);
    assert!(super::record::CapsuleRecord::decode(&encoded).is_err());
}

#[test]
fn a_cipher_opens_only_with_the_same_custody_key() {
    let cipher = cipher();
    let record = super::record::CapsuleRecord {
        capsule_ref: "a".repeat(43),
        tenant: "tenant".to_owned(),
        project: PROJECT.to_owned(),
        attempt: ATTEMPT.to_owned(),
        expires_at: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        verifier: zeroize::Zeroizing::new("verifier".to_owned()),
    };
    let sealed = cipher.seal(&record).expect("seal");
    assert!(!String::from_utf8_lossy(&sealed).contains("verifier"));
    assert_eq!(cipher.open(&sealed).expect("open").verifier.as_str(), "verifier");
    assert!(
        CapsuleCipher::from_key(XKey::new())
            .expect("other cipher")
            .open(&sealed)
            .is_err()
    );
}

#[tokio::test]
async fn open_returns_only_an_opaque_reference_and_the_s256_challenge() {
    let tenant = tenant();
    let caller = caller_for(&tenant, "connections");
    let (_, registered) = recipient();
    let store = MemoryStore::default();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let seed = seed();
    let custody = CapsuleCustody::new(
        store.clone(),
        AdmitRegistered { registered },
        CapsuleCipher::from_service_seed(&seed).expect("cipher"),
        XkeySealer::from_seed(&seed).expect("sealer"),
        clock.clone(),
    );
    let opened = custody
        .open(
            &caller,
            open_request(
                scope_for(&tenant, ATTEMPT),
                clock.system_time(),
                Duration::from_secs(60),
            ),
        )
        .await
        .expect("open");

    assert_eq!(opened.capsule_ref().len(), 43);
    assert!(
        opened
            .capsule_ref()
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
    );
    assert_eq!(opened.code_challenge().len(), 43);
    assert_eq!(opened.code_challenge_method(), "S256");

    let stored = store.entry(opened.capsule_ref()).expect("stored capsule");
    let cipher = CapsuleCipher::from_service_seed(&seed).expect("cipher");
    let record = cipher.open(&stored.1).expect("open stored record");
    assert_eq!(record.verifier.len(), 43);
    let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(record.verifier.as_bytes()));
    assert_eq!(opened.code_challenge(), expected);
    assert!(!format!("{opened:?}").contains(record.verifier.as_str()));
}

#[tokio::test]
async fn consume_seals_the_verifier_to_the_registered_recipient_once() {
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (recipient_key, registered) = recipient();
    let store = MemoryStore::default();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let seed = seed();
    let service_public =
        XKey::from_public_key(&XkeySealer::from_seed(&seed).expect("sealer").public_key()).expect("service public");
    let custody = CapsuleCustody::new(
        store.clone(),
        AdmitRegistered {
            registered: registered.clone(),
        },
        CapsuleCipher::from_service_seed(&seed).expect("cipher"),
        XkeySealer::from_seed(&seed).expect("sealer"),
        clock.clone(),
    );
    let scope = scope_for(&tenant, ATTEMPT);
    let opened = custody
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");
    let consumed = custody
        .consume(
            &caller,
            consume_request(opened.capsule_ref(), scope.clone(), &registered),
        )
        .await
        .expect("consume");

    let verifier = recipient_key
        .open(consumed.sealed_verifier().as_bytes(), &service_public)
        .expect("recipient opens verifier");
    let verifier = String::from_utf8(verifier).expect("verifier utf8");
    let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    assert_eq!(opened.code_challenge(), expected);
    assert!(!format!("{consumed:?}").contains(&verifier));
    assert!(store.entry(opened.capsule_ref()).is_none());

    let second = custody
        .consume(&caller, consume_request(opened.capsule_ref(), scope, &registered))
        .await;
    assert_eq!(second.expect_err("second consume"), CapsuleError::Denied);
}

#[tokio::test]
async fn a_wrong_scope_does_not_consume_the_capsule() {
    let original_tenant = tenant();
    let caller = caller_for(&original_tenant, "broker");
    let (_, registered) = recipient();
    let store = MemoryStore::default();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let custody = custody(store.clone(), registered.clone(), clock.clone());
    let scope = scope_for(&original_tenant, ATTEMPT);
    let opened = custody
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");

    let wrong_attempt = scope_for(&original_tenant, "attempt-other");
    assert_eq!(
        custody
            .consume(
                &caller,
                consume_request(opened.capsule_ref(), wrong_attempt, &registered)
            )
            .await
            .expect_err("wrong attempt"),
        CapsuleError::Denied
    );
    let other_tenant = tenant();
    let other_scope = scope_for(&other_tenant, ATTEMPT);
    assert_eq!(
        custody
            .consume(&caller, consume_request(opened.capsule_ref(), other_scope, &registered))
            .await
            .expect_err("wrong tenant"),
        CapsuleError::Denied
    );
    assert!(store.entry(opened.capsule_ref()).is_some());

    let consumed = custody
        .consume(&caller, consume_request(opened.capsule_ref(), scope, &registered))
        .await;
    assert!(consumed.is_ok(), "the rightful scope still consumes");
}

#[tokio::test]
async fn a_presented_xkey_that_is_not_the_registered_recipient_is_denied() {
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (_, registered) = recipient();
    let (_, other) = recipient();
    let store = MemoryStore::default();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let custody = custody(store.clone(), registered.clone(), clock.clone());
    let scope = scope_for(&tenant, ATTEMPT);
    let opened = custody
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");

    assert_eq!(
        custody
            .consume(&caller, consume_request(opened.capsule_ref(), scope.clone(), &other))
            .await
            .expect_err("unregistered recipient"),
        CapsuleError::Denied
    );
    assert!(store.entry(opened.capsule_ref()).is_some());
    assert!(
        custody
            .consume(&caller, consume_request(opened.capsule_ref(), scope, &registered))
            .await
            .is_ok()
    );
}

#[tokio::test]
async fn an_expired_capsule_is_denied_and_removed() {
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (_, registered) = recipient();
    let store = MemoryStore::default();
    let opened_clock = FixedEpochClock::from_secs(NOW_SECS);
    let service_seed = seed();
    let opened_custody = custody_with_seed(store.clone(), registered.clone(), opened_clock.clone(), &service_seed);
    let scope = scope_for(&tenant, ATTEMPT);
    let opened = opened_custody
        .open(
            &caller,
            open_request(scope.clone(), opened_clock.system_time(), Duration::from_secs(10)),
        )
        .await
        .expect("open");

    let later = FixedEpochClock::from_secs(NOW_SECS + 11);
    let later_custody = custody_with_seed(store.clone(), registered.clone(), later, &service_seed);
    assert_eq!(
        later_custody
            .consume(&caller, consume_request(opened.capsule_ref(), scope, &registered))
            .await
            .expect_err("expired"),
        CapsuleError::Denied
    );
    assert!(store.entry(opened.capsule_ref()).is_none());
}

#[tokio::test]
async fn an_open_past_the_ten_minute_ceiling_is_denied() {
    let tenant = tenant();
    let caller = caller_for(&tenant, "connections");
    let (_, registered) = recipient();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let custody = custody(MemoryStore::default(), registered, clock.clone());
    let result = custody
        .open(
            &caller,
            open_request(
                scope_for(&tenant, ATTEMPT),
                clock.system_time(),
                CAPSULE_MAX_LIFETIME + Duration::from_secs(1),
            ),
        )
        .await;
    assert_eq!(result.expect_err("ceiling"), CapsuleError::Denied);
}

#[tokio::test]
async fn concurrent_consumers_have_exactly_one_winner() {
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (_, registered) = recipient();
    let store = MemoryStore::default();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let custody = Arc::new(custody(store, registered.clone(), clock.clone()));
    let scope = scope_for(&tenant, ATTEMPT);
    let opened = custody
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");

    let mut calls = Vec::new();
    for _ in 0..16 {
        let custody = Arc::clone(&custody);
        let caller = caller.clone();
        let scope = scope.clone();
        let registered = registered.clone();
        let capsule_ref = opened.capsule_ref().to_owned();
        calls.push(tokio::spawn(async move {
            custody
                .consume(&caller, consume_request(&capsule_ref, scope, &registered))
                .await
        }));
    }
    let results = futures::future::join_all(calls).await;
    let winners = results.into_iter().filter(|result| matches!(result, Ok(Ok(_)))).count();
    assert_eq!(winners, 1);
}

async fn nats_store() -> (JetStreamTestServer, JetStreamCapsuleStore) {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    context
        .create_key_value(kv::Config {
            bucket: CAPSULE_BUCKET.to_owned(),
            history: 1,
            max_age: CAPSULE_BUCKET_MIN_MAX_AGE,
            storage: jetstream::stream::StorageType::File,
            num_replicas: 1,
            ..Default::default()
        })
        .await
        .expect("create capsule bucket");
    let store = JetStreamCapsuleStore::open(&context).await.expect("open capsule store");
    (server, store)
}

#[tokio::test]
async fn nats_capsules_survive_a_new_store_handle() {
    let (_server, store) = nats_store().await;
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (_, registered) = recipient();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let scope = scope_for(&tenant, ATTEMPT);
    let service_seed = seed();
    let opened = custody_with_seed(store, registered.clone(), clock.clone(), &service_seed)
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");

    let reopened = JetStreamCapsuleStore::open(&_server.jetstream().await)
        .await
        .expect("reopen capsule store");
    let consumed = custody_with_seed(reopened, registered.clone(), clock, &service_seed)
        .consume(&caller, consume_request(opened.capsule_ref(), scope, &registered))
        .await;
    assert!(consumed.is_ok(), "a new service instance consumes the same capsule");
}

#[tokio::test]
async fn nats_concurrent_consumers_have_exactly_one_winner() {
    let (_server, store) = nats_store().await;
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (_, registered) = recipient();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let scope = scope_for(&tenant, ATTEMPT);
    let service_seed = seed();
    let custody = Arc::new(custody_with_seed(
        store,
        registered.clone(),
        clock.clone(),
        &service_seed,
    ));
    let opened = custody
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");

    let mut calls = Vec::new();
    for _ in 0..8 {
        let caller = caller.clone();
        let scope = scope.clone();
        let registered = registered.clone();
        let capsule_ref = opened.capsule_ref().to_owned();
        let custody = custody_with_seed(
            JetStreamCapsuleStore::open(&_server.jetstream().await)
                .await
                .expect("reopen capsule store"),
            registered.clone(),
            clock.clone(),
            &service_seed,
        );
        calls.push(tokio::spawn(async move {
            custody
                .consume(&caller, consume_request(&capsule_ref, scope, &registered))
                .await
        }));
    }
    let results = futures::future::join_all(calls).await;
    let winners = results.into_iter().filter(|result| matches!(result, Ok(Ok(_)))).count();
    assert_eq!(winners, 1);
}

#[tokio::test]
async fn nats_expiry_and_wrong_scope_fail_closed() {
    let (_server, store) = nats_store().await;
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (_, registered) = recipient();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let service_seed = seed();
    let custody = custody_with_seed(store, registered.clone(), clock.clone(), &service_seed);
    let scope = scope_for(&tenant, ATTEMPT);
    let opened = custody
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(10)),
        )
        .await
        .expect("open");

    let wrong_scope = scope_for(&tenant, "attempt-other");
    assert_eq!(
        custody
            .consume(&caller, consume_request(opened.capsule_ref(), wrong_scope, &registered))
            .await
            .expect_err("wrong scope"),
        CapsuleError::Denied
    );

    let later = FixedEpochClock::from_secs(NOW_SECS + 11);
    let later_custody = custody_with_seed(
        JetStreamCapsuleStore::open(&_server.jetstream().await)
            .await
            .expect("reopen capsule store"),
        registered.clone(),
        later,
        &service_seed,
    );
    assert_eq!(
        later_custody
            .consume(&caller, consume_request(opened.capsule_ref(), scope, &registered))
            .await
            .expect_err("expired"),
        CapsuleError::Denied
    );
}

#[tokio::test]
async fn nats_storage_holds_ciphertext_not_the_verifier() {
    let (_server, store) = nats_store().await;
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (_, registered) = recipient();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let cipher = cipher();
    let custody = CapsuleCustody::new(
        store.clone(),
        AdmitRegistered {
            registered: registered.clone(),
        },
        cipher.clone(),
        XkeySealer::from_seed(&seed()).expect("sealer"),
        clock.clone(),
    );
    let scope = scope_for(&tenant, ATTEMPT);
    let opened = custody
        .open(
            &caller,
            open_request(scope, clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");

    let stored = store.read(opened.capsule_ref()).await.expect("read").expect("stored");
    let record = cipher.open(stored.sealed().as_bytes()).expect("open sealed record");
    let verifier = record.verifier.as_bytes();
    assert!(
        !stored
            .sealed()
            .as_bytes()
            .windows(verifier.len())
            .any(|window| window == verifier)
    );
    assert!(!format!("{:?}", stored.sealed()).contains(record.verifier.as_str()));
}

#[tokio::test]
async fn the_wire_handlers_open_and_consume_without_exposing_the_verifier() {
    let tenant = tenant();
    let (recipient_key, registered) = recipient();
    let seed = seed();
    let service_public =
        XKey::from_public_key(&XkeySealer::from_seed(&seed).expect("sealer").public_key()).expect("public");
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let custody = CapsuleCustody::new(
        MemoryStore::default(),
        AdmitRegistered {
            registered: registered.clone(),
        },
        CapsuleCipher::from_service_seed(&seed).expect("cipher"),
        XkeySealer::from_seed(&seed).expect("sealer"),
        clock.clone(),
    );
    let open_subject = format!(
        "{}.secrets.v1.service.connections.SecretExchangeService.OpenTransactionCapsule",
        tenant.as_str()
    );
    let open_wire = OpenTransactionCapsuleRequest {
        attempt_ref: MessageField::some(attempt_ref(ATTEMPT)),
        expires_at: MessageField::some(Timestamp::from(clock.system_time() + Duration::from_secs(60))),
    };
    let reply = answer(
        None,
        &open_wire.encode_to_vec(),
        &protobuf_only(),
        &CapsuleOpenAnswer::new(&open_subject, &custody),
    )
    .await
    .expect("open reply");
    let response: OpenTransactionCapsuleResponse =
        decode_reply(Some(&reply.headers), &reply.body, ContentType::Protobuf).expect("decode open");
    let Some(open_transaction_capsule_response::Result::Capsule(capsule)) = response.result else {
        panic!("open did not return a capsule");
    };
    let capsule = *capsule;
    assert_eq!(capsule.code_challenge_method, "S256");
    assert_eq!(capsule.code_challenge.len(), 43);
    let capsule_ref = capsule.capsule_ref.into_option().expect("capsule ref").id;
    assert_eq!(capsule_ref.len(), 43);

    let consume_subject = format!(
        "{}.secrets.v1.service.broker.SecretExchangeService.ConsumeTransactionCapsule",
        tenant.as_str()
    );
    let consume_wire = ConsumeTransactionCapsuleRequest {
        capsule_ref: MessageField::some(trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef {
            id: capsule_ref,
        }),
        attempt_ref: MessageField::some(attempt_ref(ATTEMPT)),
        requester_xkey: MessageField::some(WireRequesterXkey {
            public_key: registered.as_str().to_owned(),
        }),
    };
    let reply = answer(
        None,
        &consume_wire.encode_to_vec(),
        &protobuf_only(),
        &CapsuleConsumeAnswer::new(&consume_subject, &custody),
    )
    .await
    .expect("consume reply");
    let response: ConsumeTransactionCapsuleResponse =
        decode_reply(Some(&reply.headers), &reply.body, ContentType::Protobuf).expect("decode consume");
    let Some(consume_transaction_capsule_response::Result::Consumed(consumed)) = response.result else {
        panic!("consume did not return a sealed verifier");
    };
    let verifier = recipient_key
        .open(&consumed.xkey_sealed_verifier, &service_public)
        .expect("open sealed verifier");
    let verifier = String::from_utf8(verifier).expect("verifier utf8");
    let expected = URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()));
    assert_eq!(capsule.code_challenge, expected);
    assert!(!format!("{consumed:?}").contains(&verifier));
}

#[tokio::test]
async fn registered_admission_admits_only_the_exact_connections_service() {
    let other_tenant = tenant();
    let tenant = tenant();
    let (_, broker_xkey) = recipient();
    let registry = StaticCapsuleRegistry::new([registration_for(&tenant, "connections", "broker", &broker_xkey)])
        .expect("static registry");
    let admission = RegisteredCapsuleAdmission::new(registry);
    let scope = scope_for(&tenant, ATTEMPT);

    assert!(
        admission
            .admit_open(&caller_for(&tenant, "connections"), &scope)
            .await
            .is_ok()
    );
    assert_eq!(
        admission
            .admit_open(&caller_for(&tenant, "broker"), &scope)
            .await
            .expect_err("broker cannot open"),
        CapsuleAdmissionError::Denied
    );
    assert_eq!(
        admission
            .admit_open(&caller_for(&tenant, "connections-other"), &scope)
            .await
            .expect_err("unregistered service"),
        CapsuleAdmissionError::Denied
    );

    assert_eq!(
        admission
            .admit_open(
                &caller_for(&other_tenant, "connections"),
                &scope_for(&other_tenant, ATTEMPT)
            )
            .await
            .expect_err("unregistered tenant"),
        CapsuleAdmissionError::Denied
    );
}

#[tokio::test]
async fn registered_admission_admits_only_the_exact_broker_and_registered_xkey() {
    let tenant = tenant();
    let (_, broker_xkey) = recipient();
    let (_, other_xkey) = recipient();
    let registry = StaticCapsuleRegistry::new([registration_for(&tenant, "connections", "broker", &broker_xkey)])
        .expect("static registry");
    let admission = RegisteredCapsuleAdmission::new(registry);
    let scope = scope_for(&tenant, ATTEMPT);
    let broker = caller_for(&tenant, "broker");

    let admitted = admission
        .admit_consume(&broker, &scope, &broker_xkey)
        .await
        .expect("registered broker");
    assert_eq!(admitted.xkey(), &broker_xkey);
    assert_eq!(
        admission
            .admit_consume(&caller_for(&tenant, "connections"), &scope, &broker_xkey)
            .await
            .expect_err("connections cannot consume"),
        CapsuleAdmissionError::Denied
    );
    assert_eq!(
        admission
            .admit_consume(&broker, &scope, &other_xkey)
            .await
            .expect_err("unregistered recipient"),
        CapsuleAdmissionError::Denied
    );
}

#[tokio::test]
async fn an_unavailable_registry_fails_closed() {
    let tenant = tenant();
    let (_, broker_xkey) = recipient();
    let admission = RegisteredCapsuleAdmission::new(UnavailableCapsuleRegistry);
    let scope = scope_for(&tenant, ATTEMPT);

    assert_eq!(
        admission
            .admit_open(&caller_for(&tenant, "connections"), &scope)
            .await
            .expect_err("registry unavailable"),
        CapsuleAdmissionError::Unavailable
    );
    assert_eq!(
        admission
            .admit_consume(&caller_for(&tenant, "broker"), &scope, &broker_xkey)
            .await
            .expect_err("registry unavailable"),
        CapsuleAdmissionError::Unavailable
    );
}

#[test]
fn a_static_registry_refuses_duplicate_tenants() {
    let tenant = tenant();
    let (_, broker_xkey) = recipient();
    let registration = registration_for(&tenant, "connections", "broker", &broker_xkey);
    let error =
        StaticCapsuleRegistry::new([registration.clone(), registration]).expect_err("duplicate tenant must be refused");
    assert_eq!(error, StaticCapsuleRegistryError::DuplicateTenant(tenant));
}

#[tokio::test]
async fn a_capsule_from_another_custody_key_is_integrity_denied() {
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (_, registered) = recipient();
    let store = MemoryStore::default();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let scope = scope_for(&tenant, ATTEMPT);
    let opened = custody_with_seed(store.clone(), registered.clone(), clock.clone(), &seed())
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");

    let other = custody_with_seed(store.clone(), registered.clone(), clock, &seed());
    assert_eq!(
        other
            .consume(&caller, consume_request(opened.capsule_ref(), scope, &registered))
            .await
            .expect_err("different custody key"),
        CapsuleError::Integrity
    );
    assert!(store.entry(opened.capsule_ref()).is_some());
}

#[test]
fn the_capsule_storage_key_is_not_the_release_service_key() {
    let seed = seed();
    let cipher = CapsuleCipher::from_service_seed(&seed).expect("cipher");
    let release_key = XKey::from_seed(seed.as_str()).expect("release key");
    let record = super::record::CapsuleRecord {
        capsule_ref: "a".repeat(43),
        tenant: "tenant".to_owned(),
        project: PROJECT.to_owned(),
        attempt: ATTEMPT.to_owned(),
        expires_at: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        verifier: zeroize::Zeroizing::new("verifier".to_owned()),
    };
    let sealed = cipher.seal(&record).expect("seal");
    assert!(
        CapsuleCipher::from_key(release_key)
            .expect("release cipher")
            .open(&sealed)
            .is_err()
    );
}

fn protected_bucket_config() -> jetstream::stream::Config {
    jetstream::stream::Config {
        storage: jetstream::stream::StorageType::File,
        max_messages_per_subject: 1,
        num_replicas: 1,
        max_age: CAPSULE_BUCKET_MIN_MAX_AGE,
        deny_delete: true,
        allow_rollup: true,
        allow_direct: true,
        ..Default::default()
    }
}

#[test]
fn a_protected_capsule_bucket_is_accepted() {
    assert!(super::store::validate_bucket_config(&protected_bucket_config()).is_ok());
}

#[test]
fn every_weakening_of_the_capsule_bucket_is_refused() {
    type Weaken = fn(&mut jetstream::stream::Config);
    let cases: &[(&str, Weaken)] = &[
        ("memory storage", |config| {
            config.storage = jetstream::stream::StorageType::Memory;
        }),
        ("asynchronous persistence", |config| {
            config.persist_mode = Some(jetstream::stream::PersistenceMode::Async);
        }),
        ("interest retention", |config| {
            config.retention = RetentionPolicy::Interest;
        }),
        ("delete allowed", |config| config.deny_delete = false),
        ("unacknowledged writes", |config| config.no_ack = true),
        ("sealed", |config| config.sealed = true),
        ("message ttl", |config| config.allow_message_ttl = true),
        ("message counter", |config| config.allow_message_counter = true),
        ("subject transform", |config| {
            config.subject_transform = Some(jetstream::stream::SubjectTransform {
                source: ">".to_owned(),
                destination: "elsewhere.>".to_owned(),
            });
        }),
        ("retained history", |config| config.max_messages_per_subject = 2),
        ("no replicas", |config| config.num_replicas = 0),
        ("early expiry", |config| {
            config.max_age = CAPSULE_BUCKET_MIN_MAX_AGE - Duration::from_secs(1);
        }),
        ("mirror", |config| {
            config.mirror = Some(jetstream::stream::Source {
                name: "elsewhere".to_owned(),
                ..Default::default()
            });
        }),
        ("source", |config| {
            config.sources = Some(vec![jetstream::stream::Source {
                name: "elsewhere".to_owned(),
                ..Default::default()
            }]);
        }),
    ];

    for (name, weaken) in cases {
        let mut config = protected_bucket_config();
        weaken(&mut config);
        assert!(
            super::store::validate_bucket_config(&config).is_err(),
            "{name} must be refused"
        );
    }
}

#[tokio::test]
async fn diagnostics_never_carry_the_verifier() {
    let tenant = tenant();
    let caller = caller_for(&tenant, "broker");
    let (recipient_key, registered) = recipient();
    let store = MemoryStore::default();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let service_seed = seed();
    let custody = custody_with_seed(store, registered.clone(), clock.clone(), &service_seed);
    let scope = scope_for(&tenant, ATTEMPT);
    let opened = custody
        .open(
            &caller,
            open_request(scope.clone(), clock.system_time(), Duration::from_secs(60)),
        )
        .await
        .expect("open");
    let consumed = custody
        .consume(&caller, consume_request(opened.capsule_ref(), scope, &registered))
        .await
        .expect("consume");
    let verifier = recipient_key
        .open(
            consumed.sealed_verifier().as_bytes(),
            &XKey::from_public_key(&XkeySealer::from_seed(&service_seed).expect("sealer").public_key())
                .expect("service public"),
        )
        .expect("open verifier");
    let verifier = String::from_utf8(verifier).expect("verifier utf8");

    let record = super::record::CapsuleRecord {
        capsule_ref: "a".repeat(43),
        tenant: "tenant".to_owned(),
        project: PROJECT.to_owned(),
        attempt: ATTEMPT.to_owned(),
        expires_at: SystemTime::UNIX_EPOCH + Duration::from_secs(NOW_SECS),
        verifier: zeroize::Zeroizing::new(verifier.clone()),
    };
    let cipher = cipher();
    let sealed = cipher.seal(&record).expect("seal");
    let diagnostics = [
        format!("{record:?}"),
        format!("{opened:?}"),
        format!("{consumed:?}"),
        format!("{:?}", SealedCapsule::new(sealed).expect("sealed capsule")),
        format!("{cipher:?}"),
        CapsuleError::Denied.to_string(),
        CapsuleError::Unavailable.to_string(),
        CapsuleError::Integrity.to_string(),
        CapsuleError::Internal.to_string(),
    ];
    for diagnostic in diagnostics {
        assert!(!diagnostic.contains(&verifier), "{diagnostic}");
    }
}
