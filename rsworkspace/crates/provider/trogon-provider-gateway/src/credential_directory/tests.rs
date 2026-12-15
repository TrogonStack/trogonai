use super::*;
use async_nats::jetstream;
use buffa::Message;
use grpc_nats_micro::{ReplyError, RequestMetadata, status_codec::decode_reply};
use nkeys::KeyPair;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_provider_gateway::provider_connection::custody_inventory::CustodyEntry;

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
    let access = tempfile::NamedTempFile::new().unwrap();
    let path = access.path();
    std::fs::write(
        path,
        format!("[[readers]]\ntenant = '{tenant}'\nperson = 'alice'\nproject = 'project-a'\n"),
    )
    .unwrap();
    let service = serve(&client, path.to_owned()).await.unwrap();
    let query = |request: ListEligibleCredentialsRequest| lookup(&server, &tenant, "alice", request.encode_to_vec());
    let result = query(scope()).await.unwrap();
    assert_eq!(result.secret_refs, [reference]);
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
