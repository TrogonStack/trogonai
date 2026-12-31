#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use buffa::Enumeration as _;
use buffa::Message as _;
use futures::StreamExt as _;
use grpc_nats_micro::status_codec::{self, Outcome};
use grpc_nats_micro::{ContentType, ServiceFault};
use trogon_connector_control::authorization_attempts::ConsentCustody;
use trogon_connector_control::consent_custody::{ConsentCustodyError, NatsConsentCustody};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::google::rpc::{Code, Status};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1 as types;
use trogonai_identity_proto::trogonai::secrets::v1alpha1::SecretRef;
use trogonai_secrets_exchange_proto::v1alpha1 as exchange_v1;
use trogonai_secrets_exchange_proto::v1alpha1::open_transaction_capsule_response::Result as OpenResult;

const TENANT: &str = "tenant";
const RUNTIME_SERVICE: &str = "connections";
const CAPSULE_SUBJECT: &str = "tenant.secrets.v1.service.connections.SecretExchangeService.OpenTransactionCapsule";

fn request() -> exchange_v1::OpenTransactionCapsuleRequest {
    exchange_v1::OpenTransactionCapsuleRequest {
        attempt_ref: types::AuthorizationAttemptRef {
            attempt_id: types::AuthorizationAttemptId {
                value: "attempt".to_owned(),
            }
            .into(),
            resource_parent: types::ProjectResourceParent {
                project_id: trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId {
                    value: "project".to_owned(),
                }
                .into(),
            }
            .into(),
        }
        .into(),
        expires_at: buffa_types::google::protobuf::Timestamp {
            seconds: 2_000_000_000,
            nanos: 0,
            ..Default::default()
        }
        .into(),
    }
}

fn capsule() -> exchange_v1::TransactionCapsule {
    exchange_v1::TransactionCapsule {
        capsule_ref: SecretRef { id: "a".repeat(43) }.into(),
        code_challenge: "c".repeat(43),
        code_challenge_method: "S256".to_owned(),
    }
}

fn response(result: OpenResult) -> exchange_v1::OpenTransactionCapsuleResponse {
    exchange_v1::OpenTransactionCapsuleResponse { result: Some(result) }
}

async fn serve_once(
    client: async_nats::Client,
    reply: exchange_v1::OpenTransactionCapsuleResponse,
) -> tokio::task::JoinHandle<exchange_v1::OpenTransactionCapsuleRequest> {
    let mut subscription = client.subscribe(CAPSULE_SUBJECT).await.expect("subscribe");
    tokio::spawn(async move {
        let message = subscription.next().await.expect("capsule request");
        let request = exchange_v1::OpenTransactionCapsuleRequest::decode_from_slice(&message.payload)
            .expect("decode capsule request");
        let reply_subject = message.reply.expect("reply subject");
        client
            .publish(reply_subject, reply.encode_to_vec().into())
            .await
            .expect("publish capsule response");
        request
    })
}

async fn serve_fault_once(client: async_nats::Client, fault: ServiceFault) -> tokio::task::JoinHandle<()> {
    let mut subscription = client.subscribe(CAPSULE_SUBJECT).await.expect("subscribe");
    tokio::spawn(async move {
        let message = subscription.next().await.expect("capsule request");
        let reply_subject = message.reply.expect("reply subject");
        let encoded = status_codec::encode_reply(Outcome::Error(fault), ContentType::Protobuf).expect("encode fault");
        client
            .publish_with_headers(reply_subject, encoded.headers, encoded.body)
            .await
            .expect("publish fault");
    })
}

#[tokio::test]
async fn opens_the_capsule_on_the_trusted_secrets_exchange_route() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let expected = request();
    let served = serve_once(client.clone(), response(OpenResult::from(capsule()))).await;
    let custody = NatsConsentCustody::new(client, TENANT, RUNTIME_SERVICE).expect("custody");

    let opened = custody.open_capsule(expected.clone()).await.expect("open capsule");

    assert_eq!(opened, capsule());
    assert_eq!(served.await.expect("served request"), expected);
}

#[tokio::test]
async fn maps_a_custody_failure_result_to_a_refusal() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let failure = exchange_v1::ResolveFailure {
        category: exchange_v1::ResolveFailureCategory::RESOLVE_FAILURE_CATEGORY_DENIED.into(),
        retry_after: Default::default(),
    };
    let served = serve_once(client.clone(), response(OpenResult::from(failure))).await;
    let custody = NatsConsentCustody::new(client, TENANT, RUNTIME_SERVICE).expect("custody");

    let error = custody.open_capsule(request()).await.expect_err("refused");

    assert!(
        matches!(&error, ConsentCustodyError::Refused(message) if message.contains("DENIED")),
        "unexpected error: {error:?}"
    );
    served.await.expect("served request");
}

#[tokio::test]
async fn rejects_a_capsule_that_is_not_an_s256_pkce_challenge() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let mut invalid = capsule();
    invalid.code_challenge_method = "plain".to_owned();
    let served = serve_once(client.clone(), response(OpenResult::from(invalid))).await;
    let custody = NatsConsentCustody::new(client, TENANT, RUNTIME_SERVICE).expect("custody");

    let error = custody.open_capsule(request()).await.expect_err("invalid capsule");

    assert!(
        matches!(error, ConsentCustodyError::InvalidCapsule(_)),
        "unexpected error: {error:?}"
    );
    served.await.expect("served request");
}

#[tokio::test]
async fn maps_the_micro_error_channel_to_a_refusal() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let fault = ServiceFault::new(Status {
        code: Code::UNAVAILABLE.to_i32(),
        message: "custody is unavailable".to_owned(),
        details: Vec::new(),
    })
    .expect("fault");
    let served = serve_fault_once(client.clone(), fault).await;
    let custody = NatsConsentCustody::new(client, TENANT, RUNTIME_SERVICE).expect("custody");

    let error = custody.open_capsule(request()).await.expect_err("refused");

    assert!(
        matches!(&error, ConsentCustodyError::Refused(message) if message.contains("UNAVAILABLE")),
        "unexpected error: {error:?}"
    );
    served.await.expect("served fault");
}

#[tokio::test]
async fn rejects_route_tokens_that_could_escape_the_custody_namespace() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;

    assert!(NatsConsentCustody::new(client.clone(), "tenant.>", RUNTIME_SERVICE).is_err());
    assert!(NatsConsentCustody::new(client.clone(), TENANT, "connections.other").is_err());
    assert!(NatsConsentCustody::new(client, "", RUNTIME_SERVICE).is_err());
}

#[tokio::test]
async fn rejects_scoped_inbox_tokens_that_could_escape_the_custody_namespace() {
    let config = trogon_nats::NatsConfig::new(vec!["nats://127.0.0.1:4222".to_owned()], trogon_nats::NatsAuth::None);

    assert!(
        NatsConsentCustody::connect(&config, "tenant.>", RUNTIME_SERVICE, std::time::Duration::from_secs(1))
            .await
            .is_err()
    );
    assert!(
        NatsConsentCustody::connect(&config, TENANT, "connections.other", std::time::Duration::from_secs(1))
            .await
            .is_err()
    );
}
