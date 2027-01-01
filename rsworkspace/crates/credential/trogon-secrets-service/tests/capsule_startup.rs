#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::time::Duration;

use async_nats::jetstream::{self, kv};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use buffa::{Message as _, MessageField};
use buffa_types::google::protobuf::Timestamp;
use grpc_nats_micro::ContentType;
use grpc_nats_micro::status_codec::decode_reply;
use nkeys::{KeyPair, XKey};
use sha2::{Digest as _, Sha256};
use trogon_credential_domain::RuntimeServiceId;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_secrets_service::capsule::{
    CAPSULE_BUCKET, CAPSULE_BUCKET_MIN_MAX_AGE, CapsuleCipher, CapsuleServer, CapsuleServerError,
    CapsuleServiceRegistration, JetStreamCapsuleStoreError, RegisteredCapsuleAdmission, StaticCapsuleRegistry,
};
use trogon_secrets_service::{AdmissionLimit, RequesterXkey, TenantAccount, XkeySealer};
use trogon_std::time::FixedEpochClock;
use trogon_std::{EpochClock, SecretString};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::{
    AuthorizationAttemptId, AuthorizationAttemptRef, ProjectResourceParent,
};
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use trogonai_secrets_exchange_proto::v1alpha1::{
    ConsumeTransactionCapsuleRequest, ConsumeTransactionCapsuleResponse, OpenTransactionCapsuleRequest,
    OpenTransactionCapsuleResponse, RequesterXkey as WireRequesterXkey, ResolveFailureCategory,
    consume_transaction_capsule_response, open_transaction_capsule_response,
};

const PROJECT: &str = "project-7";
const ATTEMPT: &str = "attempt-3";
const NOW_SECS: u64 = 1_800_000_000;

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account")
}

fn attempt_ref() -> AuthorizationAttemptRef {
    AuthorizationAttemptRef {
        attempt_id: MessageField::some(AuthorizationAttemptId {
            value: ATTEMPT.to_owned(),
        }),
        resource_parent: MessageField::some(ProjectResourceParent {
            project_id: MessageField::some(ProjectId {
                value: PROJECT.to_owned(),
            }),
        }),
    }
}

fn service_id(value: &str) -> RuntimeServiceId {
    RuntimeServiceId::new(value).expect("runtime service")
}

fn seed() -> SecretString {
    SecretString::new(XKey::new().seed().expect("xkey seed")).expect("secret seed")
}

fn client_options(inbox_prefix: String) -> async_nats::ConnectOptions {
    async_nats::ConnectOptions::new()
        .custom_inbox_prefix(inbox_prefix)
        .request_timeout(Some(Duration::from_secs(10)))
}

async fn create_bucket(context: &jetstream::Context) {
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
}

struct Fixture {
    server: JetStreamTestServer,
    tenant: TenantAccount,
    broker_key: XKey,
    registered_xkey: RequesterXkey,
    service_seed: SecretString,
    clock: FixedEpochClock,
    shutdown: tokio_util::sync::CancellationToken,
    running: tokio::task::JoinHandle<Result<(), CapsuleServerError>>,
}

async fn serve() -> Fixture {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    create_bucket(&context).await;
    let tenant = tenant();
    let broker_key = XKey::new();
    let registered_xkey = RequesterXkey::parse(&broker_key.public_key()).expect("broker xkey");
    let registry = StaticCapsuleRegistry::new([CapsuleServiceRegistration::new(
        tenant.clone(),
        service_id("connections"),
        service_id("broker"),
        registered_xkey.clone(),
    )])
    .expect("registry");
    let service_seed = seed();
    let clock = FixedEpochClock::from_secs(NOW_SECS);
    let capsule = CapsuleServer::bind_protected(
        server.client().await,
        &context,
        RegisteredCapsuleAdmission::new(registry),
        CapsuleCipher::from_service_seed(&service_seed).expect("cipher"),
        XkeySealer::from_seed(&service_seed).expect("sealer"),
        clock.clone(),
        AdmissionLimit::default(),
    )
    .await
    .expect("bind capsule server");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let running = tokio::spawn(capsule.run(shutdown.clone()));
    Fixture {
        server,
        tenant,
        broker_key,
        registered_xkey,
        service_seed,
        clock,
        shutdown,
        running,
    }
}

fn open_request(clock: &FixedEpochClock) -> OpenTransactionCapsuleRequest {
    OpenTransactionCapsuleRequest {
        attempt_ref: MessageField::some(attempt_ref()),
        expires_at: MessageField::some(Timestamp::from(clock.system_time() + Duration::from_secs(60))),
    }
}

async fn open_capsule(
    client: &async_nats::Client,
    tenant: &TenantAccount,
    service: &str,
    request: &OpenTransactionCapsuleRequest,
) -> OpenTransactionCapsuleResponse {
    let reply = client
        .request(
            format!("{tenant}.secrets.v1.service.{service}.SecretExchangeService.OpenTransactionCapsule"),
            request.encode_to_vec().into(),
        )
        .await
        .expect("open reply");
    decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("open response")
}

#[tokio::test]
async fn the_protected_capsule_server_opens_and_consumes_once() {
    let fixture = serve().await;
    let connections = client_options(format!("_INBOX.{}.service.connections", fixture.tenant))
        .connect(fixture.server.address())
        .await
        .expect("connections client");
    let broker = client_options(format!("_INBOX.{}.service.broker", fixture.tenant))
        .connect(fixture.server.address())
        .await
        .expect("broker client");

    let opened = open_capsule(
        &connections,
        &fixture.tenant,
        "connections",
        &open_request(&fixture.clock),
    )
    .await;
    let Some(open_transaction_capsule_response::Result::Capsule(capsule)) = opened.result else {
        panic!("the connections service did not receive a capsule");
    };
    assert_eq!(capsule.code_challenge_method, "S256");

    let consume = ConsumeTransactionCapsuleRequest {
        capsule_ref: capsule.capsule_ref,
        attempt_ref: MessageField::some(attempt_ref()),
        requester_xkey: MessageField::some(WireRequesterXkey {
            public_key: fixture.registered_xkey.as_str().to_owned(),
        }),
    };
    let payload: bytes::Bytes = consume.encode_to_vec().into();
    let reply = broker
        .request(
            format!(
                "{}.secrets.v1.service.broker.SecretExchangeService.ConsumeTransactionCapsule",
                fixture.tenant
            ),
            payload.clone(),
        )
        .await
        .expect("consume reply");
    let consumed: ConsumeTransactionCapsuleResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("consume response");
    let Some(consume_transaction_capsule_response::Result::Consumed(consumed)) = consumed.result else {
        panic!("the broker did not receive the verifier");
    };
    let sender = XKey::from_public_key(
        &XkeySealer::from_seed(&fixture.service_seed)
            .expect("sealer")
            .public_key(),
    )
    .expect("service public");
    let verifier = fixture
        .broker_key
        .open(&consumed.xkey_sealed_verifier, &sender)
        .expect("open verifier");
    assert_eq!(
        capsule.code_challenge,
        URL_SAFE_NO_PAD.encode(Sha256::digest(&verifier))
    );

    let replay = broker
        .request(
            format!(
                "{}.secrets.v1.service.broker.SecretExchangeService.ConsumeTransactionCapsule",
                fixture.tenant
            ),
            payload,
        )
        .await
        .expect("replay reply");
    let replay: ConsumeTransactionCapsuleResponse =
        decode_reply(replay.headers.as_ref(), &replay.payload, ContentType::Protobuf).expect("replay response");
    assert!(matches!(
        replay.result,
        Some(consume_transaction_capsule_response::Result::Failure(_))
    ));

    fixture.shutdown.cancel();
    fixture
        .running
        .await
        .expect("capsule server task")
        .expect("clean shutdown");
}

#[tokio::test]
async fn the_protected_capsule_server_refuses_unregistered_callers_and_recipients() {
    let fixture = serve().await;
    let intruder = client_options(format!("_INBOX.{}.service.intruder", fixture.tenant))
        .connect(fixture.server.address())
        .await
        .expect("intruder client");
    let opened = open_capsule(&intruder, &fixture.tenant, "intruder", &open_request(&fixture.clock)).await;
    let Some(open_transaction_capsule_response::Result::Failure(failure)) = opened.result else {
        panic!("an unregistered caller opened a capsule");
    };
    assert_eq!(
        failure.category.as_known(),
        Some(ResolveFailureCategory::RESOLVE_FAILURE_CATEGORY_DENIED)
    );

    let connections = client_options(format!("_INBOX.{}.service.connections", fixture.tenant))
        .connect(fixture.server.address())
        .await
        .expect("connections client");
    let opened = open_capsule(
        &connections,
        &fixture.tenant,
        "connections",
        &open_request(&fixture.clock),
    )
    .await;
    let Some(open_transaction_capsule_response::Result::Capsule(capsule)) = opened.result else {
        panic!("the connections service did not receive a capsule");
    };
    let (_, other_xkey) = {
        let key = XKey::new();
        let requester = RequesterXkey::parse(&key.public_key()).expect("other xkey");
        (key, requester)
    };
    let consume = ConsumeTransactionCapsuleRequest {
        capsule_ref: capsule.capsule_ref,
        attempt_ref: MessageField::some(attempt_ref()),
        requester_xkey: MessageField::some(WireRequesterXkey {
            public_key: other_xkey.as_str().to_owned(),
        }),
    };
    let broker = client_options(format!("_INBOX.{}.service.broker", fixture.tenant))
        .connect(fixture.server.address())
        .await
        .expect("broker client");
    let reply = broker
        .request(
            format!(
                "{}.secrets.v1.service.broker.SecretExchangeService.ConsumeTransactionCapsule",
                fixture.tenant
            ),
            consume.encode_to_vec().into(),
        )
        .await
        .expect("consume reply");
    let consumed: ConsumeTransactionCapsuleResponse =
        decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf).expect("consume response");
    assert!(matches!(
        consumed.result,
        Some(consume_transaction_capsule_response::Result::Failure(_))
    ));

    fixture.shutdown.cancel();
    fixture
        .running
        .await
        .expect("capsule server task")
        .expect("clean shutdown");
}

#[tokio::test]
async fn bind_protected_refuses_an_unprotected_bucket() {
    let server = JetStreamTestServer::start().await;
    let context = server.jetstream().await;
    context
        .create_key_value(kv::Config {
            bucket: CAPSULE_BUCKET.to_owned(),
            history: 2,
            max_age: CAPSULE_BUCKET_MIN_MAX_AGE,
            storage: jetstream::stream::StorageType::File,
            num_replicas: 1,
            ..Default::default()
        })
        .await
        .expect("create unprotected capsule bucket");
    let tenant = tenant();
    let broker_key = XKey::new();
    let registry = StaticCapsuleRegistry::new([CapsuleServiceRegistration::new(
        tenant,
        service_id("connections"),
        service_id("broker"),
        RequesterXkey::parse(&broker_key.public_key()).expect("broker xkey"),
    )])
    .expect("registry");
    let service_seed = seed();
    let result = CapsuleServer::bind_protected(
        server.client().await,
        &context,
        RegisteredCapsuleAdmission::new(registry),
        CapsuleCipher::from_service_seed(&service_seed).expect("cipher"),
        XkeySealer::from_seed(&service_seed).expect("sealer"),
        FixedEpochClock::from_secs(NOW_SECS),
        AdmissionLimit::default(),
    )
    .await;
    assert!(matches!(
        result,
        Err(CapsuleServerError::Store(JetStreamCapsuleStoreError::UnsafeBucket))
    ));
}
