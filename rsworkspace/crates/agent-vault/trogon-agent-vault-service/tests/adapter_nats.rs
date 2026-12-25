//! The trusted-fill and sandbox-binding adapters against a real NATS server
//! and a stand-in worker.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use buffa::Message as _;
use bytes::Bytes;
use futures::StreamExt as _;
use trogon_agent_vault_domain::domain::{
    AttemptId, IdempotencyKey, LeaseId, Origin, SecretRef, SecretVersion, SessionId, UseFailureReason, VariableName,
    Website,
};
use trogon_agent_vault_service::adapters::sandbox_binding::{NatsSandboxBinding, SANDBOX_BIND_SUBJECT};
use trogon_agent_vault_service::adapters::trusted_fill::{NatsTrustedFill, TRUSTED_FILL_SUBJECT};
use trogon_agent_vault_service::ports::{Profile, SandboxBindingProcessor, TrustedFillProcessor};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;
use trogonai_proto::agent_vault::types_v1alpha1::VaultUseFailureReason;
use trogonai_proto::agent_vault::{SandboxBindReplyCase, TrustedFillReplyCase, TrustedFillRequestCase};

type Seen = Arc<Mutex<Vec<Vec<u8>>>>;

/// Answers every request on `subject` with `reply`, recording the payloads.
async fn worker(client: async_nats::Client, subject: &str, reply: Vec<u8>) -> Seen {
    let seen = Seen::default();
    let mut subscription = client.subscribe(subject.to_owned()).await.unwrap();
    client.flush().await.unwrap();
    let record = seen.clone();
    tokio::spawn(async move {
        while let Some(message) = subscription.next().await {
            record.lock().unwrap().push(message.payload.to_vec());
            if let Some(to) = message.reply {
                client.publish(to, Bytes::from(reply.clone())).await.unwrap();
            }
        }
    });
    seen
}

fn done() -> Vec<u8> {
    proto::TrustedFillReply {
        outcome: Some(TrustedFillReplyCase::Done(Box::default())),
    }
    .encode_to_vec()
}

fn failed(reason: VaultUseFailureReason) -> Vec<u8> {
    proto::TrustedFillReply {
        outcome: Some(TrustedFillReplyCase::Failed(Box::new(proto::TrustedFillFailed {
            reason: reason.into(),
        }))),
    }
    .encode_to_vec()
}

fn version() -> SecretVersion {
    SecretVersion::new(3).unwrap()
}

fn session() -> SessionId {
    SessionId::parse("page-1").unwrap()
}

fn fill_key() -> IdempotencyKey {
    IdempotencyKey::for_attempt(&AttemptId::parse(&format!("att_{}", uuid::Uuid::now_v7())).unwrap())
}

fn login() -> Profile {
    Profile::Login {
        username: "alice@example.com".into(),
        display_label: None,
    }
}

#[tokio::test]
async fn sign_in_sends_only_references_and_maps_the_reply() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let secret = SecretRef::parse("vault-item/abc").unwrap();
    let website = Website::parse("example.com").unwrap();

    let seen = worker(client.clone(), TRUSTED_FILL_SUBJECT, done()).await;
    let fill = NatsTrustedFill::new(client.clone()).with_timeout(Duration::from_secs(5));
    fill.sign_in(&secret, version(), &login(), &website, &session(), &fill_key(), None)
        .await
        .unwrap();
    let payload = seen.lock().unwrap()[0].clone();
    let request = proto::TrustedFillRequest::decode_from_slice(&payload).unwrap();
    let Some(TrustedFillRequestCase::SignIn(sign_in)) = request.action else {
        panic!("expected a sign-in request");
    };
    assert_eq!(sign_in.secret_ref, "vault-item/abc");
    assert_eq!(sign_in.username, "alice@example.com");
    assert_eq!(sign_in.website, "example.com");
    assert_eq!(sign_in.session_id, "page-1");
    assert_eq!(sign_in.secret_version, 3);
    assert!(sign_in.idempotency_key.starts_with("agent-vault:attempt:"));
    assert_eq!(sign_in.allowed_origin, None);

    let contact = Profile::Contact {
        display_label: None,
        full_name: Some("Alice".into()),
        email: Some("a@example.com".into()),
        phone: None,
        address: None,
    };
    let origin = Origin::parse("https://shop.example.com").unwrap();
    let seen = worker(client.clone(), TRUSTED_FILL_SUBJECT, done()).await;
    let fill = NatsTrustedFill::new(client.clone()).with_timeout(Duration::from_secs(5));
    fill.fill_contact(&contact, &origin, false, &session(), &fill_key())
        .await
        .unwrap();
    let payload = seen.lock().unwrap()[0].clone();
    let request = proto::TrustedFillRequest::decode_from_slice(&payload).unwrap();
    let Some(TrustedFillRequestCase::FillContact(fill_contact)) = request.action else {
        panic!("expected a contact fill request");
    };
    assert_eq!(fill_contact.allowed_origin.as_deref(), Some("https://shop.example.com"));
}

#[tokio::test]
async fn sign_in_forwards_the_named_origin() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let secret = SecretRef::parse("vault-item/abc").unwrap();
    let website = Website::parse("example.com").unwrap();
    let origin = Origin::parse("http://localhost:8080").unwrap();

    let seen = worker(client.clone(), TRUSTED_FILL_SUBJECT, done()).await;
    let fill = NatsTrustedFill::new(client).with_timeout(Duration::from_secs(5));
    fill.sign_in(
        &secret,
        version(),
        &login(),
        &website,
        &session(),
        &fill_key(),
        Some(&origin),
    )
    .await
    .unwrap();

    let payload = seen.lock().unwrap()[0].clone();
    let request = proto::TrustedFillRequest::decode_from_slice(&payload).unwrap();
    let Some(TrustedFillRequestCase::SignIn(sign_in)) = request.action else {
        panic!("expected a sign-in request");
    };
    assert_eq!(sign_in.allowed_origin.as_deref(), Some("http://localhost:8080"));
}

#[tokio::test]
async fn a_worker_failure_is_mapped_and_a_reason_that_does_not_apply_is_replaced() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let secret = SecretRef::parse("vault-item/abc").unwrap();
    let website = Website::parse("example.com").unwrap();
    let fill = NatsTrustedFill::new(client.clone())
        .with_subject("test.fill.rejected")
        .with_timeout(Duration::from_secs(5));
    worker(
        client.clone(),
        "test.fill.rejected",
        failed(VaultUseFailureReason::VAULT_USE_FAILURE_REASON_CREDENTIALS_REJECTED),
    )
    .await;
    assert_eq!(
        fill.sign_in(&secret, version(), &login(), &website, &session(), &fill_key(), None)
            .await,
        Err(UseFailureReason::CredentialsRejected)
    );

    let fill = NatsTrustedFill::new(client.clone())
        .with_subject("test.fill.card")
        .with_timeout(Duration::from_secs(5));
    worker(
        client,
        "test.fill.card",
        failed(VaultUseFailureReason::VAULT_USE_FAILURE_REASON_CARD_DECLINED),
    )
    .await;
    assert_eq!(
        fill.sign_in(&secret, version(), &login(), &website, &session(), &fill_key(), None)
            .await,
        Err(UseFailureReason::FillIncomplete)
    );
}

#[tokio::test]
async fn no_worker_leaves_the_form_unfinished() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let fill = NatsTrustedFill::new(client).with_timeout(Duration::from_millis(500));
    let result = fill
        .sign_in(
            &SecretRef::parse("vault-item/abc").unwrap(),
            version(),
            &login(),
            &Website::parse("example.com").unwrap(),
            &session(),
            &fill_key(),
            None,
        )
        .await;
    assert_eq!(result, Err(UseFailureReason::FillIncomplete));
}

#[tokio::test]
async fn bind_sends_references_and_returns_the_lease() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let reply = proto::SandboxBindReply {
        outcome: Some(SandboxBindReplyCase::Bound(Box::new(proto::SandboxBound {
            lease_id: "lease-1".into(),
        }))),
    }
    .encode_to_vec();
    let key = IdempotencyKey::for_attempt(&AttemptId::parse(&format!("att_{}", uuid::Uuid::now_v7())).unwrap());
    let seen = worker(client.clone(), SANDBOX_BIND_SUBJECT, reply).await;
    let binding = NatsSandboxBinding::new(client).with_timeout(Duration::from_secs(5));
    let lease = binding
        .bind(
            &SecretRef::parse("vault-item/abc").unwrap(),
            SecretVersion::new(3).unwrap(),
            &VariableName::parse("API_TOKEN").unwrap(),
            &SessionId::parse("session-1").unwrap(),
            &key,
        )
        .await
        .unwrap();
    assert_eq!(lease, LeaseId::parse("lease-1").unwrap());
    let request = proto::SandboxBindRequest::decode_from_slice(&seen.lock().unwrap()[0]).unwrap();
    assert_eq!(request.secret_ref, "vault-item/abc");
    assert_eq!(request.variable_name, "API_TOKEN");
    assert_eq!(request.session_id, "session-1");
    assert_eq!(request.idempotency_key, key.as_str());
    assert_eq!(request.secret_version, 3);
}

#[tokio::test]
async fn bind_without_a_worker_is_a_lease_failure() {
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let key = IdempotencyKey::for_attempt(&AttemptId::parse(&format!("att_{}", uuid::Uuid::now_v7())).unwrap());
    let binding = NatsSandboxBinding::new(client).with_timeout(Duration::from_millis(500));
    let result = binding
        .bind(
            &SecretRef::parse("vault-item/abc").unwrap(),
            SecretVersion::FIRST,
            &VariableName::parse("API_TOKEN").unwrap(),
            &SessionId::parse("session-1").unwrap(),
            &key,
        )
        .await;
    assert_eq!(result, Err(UseFailureReason::LeaseUnavailable));
}
