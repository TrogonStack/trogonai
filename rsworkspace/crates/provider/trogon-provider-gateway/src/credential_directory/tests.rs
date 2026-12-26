use super::*;
use async_nats::jetstream;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message;
use grpc_nats_micro::{ReplyError, RequestMetadata, status_codec::decode_reply};
use nkeys::KeyPair;
use trogon_model_access::provider_connection::custody_inventory::CustodyEntry;
use trogon_nats::test_support::JetStreamTestServer;

use crate::test_registration::digest_for;

fn subject(tenant: &str, person: &str) -> String {
    format!("{tenant}.model_access.v1.person.{person}.{SERVICE}.{METHOD}")
}

fn scope() -> ListEligibleCredentialsRequest {
    ListEligibleCredentialsRequest {
        parent_node_id: "project-a".into(),
        provider_id: "openai".into(),
        base_url: "https://api.openai.com/v1".into(),
    }
}

fn anthropic_scope() -> ListEligibleCredentialsRequest {
    ListEligibleCredentialsRequest {
        parent_node_id: "project-a".into(),
        provider_id: "anthropic".into(),
        base_url: "https://api.anthropic.com".into(),
    }
}

#[test]
fn admission_requires_a_tenant_person_and_their_own_inbox() {
    let tenant = KeyPair::new_account().public_key();
    let expected = subject(&tenant, "alice");
    let inbox = format!("_INBOX.{tenant}.person.alice.connection.nonce");
    let admits = |subject: &str, reply: Option<&str>| {
        Caller::parse(SERVICE, METHOD, RequestMetadata { subject, reply }).is_some()
    };
    assert!(admits(&expected, Some(&inbox)));
    assert!(!admits(&expected, None));
    for reply in [
        inbox.replace("alice", "bob"),
        inbox.replace(&tenant, &KeyPair::new_account().public_key()),
        inbox.replace("nonce", ">"),
        expected.clone(),
    ] {
        assert!(!admits(&expected, Some(&reply)));
    }
    for invalid in [
        subject("tenant", "alice"),
        expected.replace(".person.", ".service."),
        expected.replace(".person.", ".agent."),
        expected.replace("alice", "bad.id"),
        expected.replace(METHOD, "Other"),
    ] {
        assert!(!admits(&invalid, Some(&inbox)));
    }
}

async fn lookup(
    server: &JetStreamTestServer,
    tenant: &str,
    person: &str,
    body: Vec<u8>,
) -> Result<ListEligibleCredentialsResponse, ReplyError> {
    let relay = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.person.{person}"))
        .connect(server.address())
        .await
        .unwrap();
    let mut headers = async_nats::HeaderMap::new();
    headers.insert("X-A2a-Caller-Id", "alice");
    let response = relay
        .request_with_headers(subject(tenant, person), headers, body.into())
        .await
        .unwrap();
    decode_reply(response.headers.as_ref(), &response.payload, ContentType::Protobuf)
}

fn assert_fault(result: Result<ListEligibleCredentialsResponse, ReplyError>, code: Code) {
    let Err(ReplyError::Service(error)) = result else {
        panic!("expected a service fault")
    };
    assert_eq!(error.code().code(), code);
}

#[tokio::test]
async fn directory_enforces_live_project_access_over_nats_and_returns_only_references() {
    let tenant = KeyPair::new_account().public_key();
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let client = server.client().await;
    let js = jetstream::new(client.clone());
    js.create_stream(jetstream::stream::Config {
        name: "PROVIDER_CREDENTIAL_CUSTODY".to_owned(),
        subjects: vec!["model-access.custody.credentials.*.*".to_owned()],
        allow_atomic_publish: true,
        deny_delete: true,
        deny_purge: true,
        ..Default::default()
    })
    .await
    .unwrap();
    let inventory = ProviderCustodyInventory::open(&js).await.unwrap();
    let reference = "A".repeat(43);
    let entry: CustodyEntry = serde_json::from_value(serde_json::json!({
        "tenant":tenant,"secret_ref":reference, "provider_id":"openai", "parent_node_id":"project-a",
        "base_url":"https://api.openai.com/v1", "credential_owner":"project-a","credential_id":uuid::Uuid::new_v4().to_string()
    })).unwrap();
    inventory.publish(entry).await.unwrap();
    let anthropic_reference = URL_SAFE_NO_PAD.encode([1u8; 32]);
    let anthropic_entry: CustodyEntry = serde_json::from_value(serde_json::json!({
        "tenant":tenant,"secret_ref":anthropic_reference, "provider_id":"anthropic", "parent_node_id":"project-a",
        "base_url":"https://api.anthropic.com", "credential_owner":"project-a","credential_id":uuid::Uuid::new_v4().to_string()
    })).unwrap();
    inventory.publish(anthropic_entry).await.unwrap();
    let access = tempfile::NamedTempFile::new().unwrap();
    let path = access.path();
    std::fs::write(
        path,
        format!(
            "[[readers]]\ntenant = '{tenant}'\nperson = 'alice'\nproject = 'project-a'\n\n[[registrations]]\ntenant = '{tenant}'\nperson = 'alice'\nproject = 'project-a'\nconnection_id = 'anthropic-main'\nbinding_id = 'binding-anthropic'\nsecret_ref = '{anthropic_reference}'\nserved_model = 'claude-sonnet-4-5-20250929'\nendpoint = 'anthropic-messages'\ncatalog_model_id = 'claude-3-7-sonnet'\ncatalog_version = 'v1'\ncatalog_definition_sha256 = '{}'\n",
            hex::encode(digest_for(b"catalog definition").value)
        ),
    )
    .unwrap();
    let service = serve(&client, path.to_owned()).await.unwrap();
    let query = |request: ListEligibleCredentialsRequest| lookup(&server, &tenant, "alice", request.encode_to_vec());
    let result = query(scope()).await.unwrap();
    assert_eq!(result.secret_refs, [reference]);
    let anthropic = query(anthropic_scope()).await.unwrap();
    assert_eq!(anthropic.secret_refs, [anthropic_reference]);
    assert_eq!(anthropic.credential_options.len(), 1);
    assert_eq!(anthropic.credential_options[0].connection_id, "anthropic-main");
    assert_eq!(
        anthropic.credential_options[0].served_model,
        "claude-sonnet-4-5-20250929"
    );
    for rejected in [
        ListEligibleCredentialsRequest {
            parent_node_id: "project-b".into(),
            ..scope()
        },
        ListEligibleCredentialsRequest {
            provider_id: "other".into(),
            ..scope()
        },
        ListEligibleCredentialsRequest {
            base_url: "https://different.example/v1".into(),
            ..scope()
        },
    ] {
        assert_fault(query(rejected).await, Code::PERMISSION_DENIED);
    }
    assert_fault(
        lookup(&server, &tenant, "bob", scope().encode_to_vec()).await,
        Code::PERMISSION_DENIED,
    );
    assert_fault(
        lookup(
            &server,
            &KeyPair::new_account().public_key(),
            "alice",
            scope().encode_to_vec(),
        )
        .await,
        Code::PERMISSION_DENIED,
    );
    assert_fault(
        lookup(&server, &tenant, "alice", vec![255]).await,
        Code::INVALID_ARGUMENT,
    );
    assert_fault(
        query(ListEligibleCredentialsRequest {
            parent_node_id: "a".repeat(257),
            ..scope()
        })
        .await,
        Code::INVALID_ARGUMENT,
    );
    std::fs::write(path, "readers = []").unwrap();
    assert_fault(query(scope()).await, Code::PERMISSION_DENIED);
    std::fs::write(path, "invalid").unwrap();
    assert_fault(query(scope()).await, Code::UNAVAILABLE);
    service.stop().await.unwrap();
}

#[tokio::test]
async fn one_openai_reference_may_back_both_managed_protocols() {
    let tenant = KeyPair::new_account().public_key();
    let reference = URL_SAFE_NO_PAD.encode([2u8; 32]);
    let row = |connection: &str, endpoint: &str| {
        format!(
            "[[registrations]]\ntenant = '{tenant}'\nperson = 'alice'\nproject = 'project-a'\nconnection_id = '{connection}'\nbinding_id = 'binding-{connection}'\nsecret_ref = '{reference}'\nserved_model = 'gpt-4.1-2025-04-14'\nendpoint = '{endpoint}'\ncatalog_model_id = 'gpt-4.1'\ncatalog_version = 'v1'\ncatalog_definition_sha256 = '{}'\n",
            hex::encode(digest_for(b"catalog definition").value)
        )
    };
    let access = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        access.path(),
        row("openai-responses", "openai") + &row("openai-chat", "openai-chat-completions"),
    )
    .unwrap();

    assert!(Policy::load(access.path()).await.is_ok());
}
