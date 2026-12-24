use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic::{AtomicBool, Ordering};

use async_nats::jetstream;
use axum::{Json, Router, extract::Query, routing::get};
use buffa::Message;
use grpc_nats_micro::{ReplyError, RequestMetadata, status_codec::decode_reply};
use nkeys::KeyPair;
use serde_json::{Value, json};
use tokio::net::TcpListener;
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_proto::google::rpc::Code;
use trogonai_proto::nats_administration::administration::v1alpha1::{
    EnvironmentHealthState, GetEnvironmentInventoryRequest, GetEnvironmentInventoryResponse, InventorySectionState,
};

use super::*;

fn subject(tenant: &str, person: &str) -> String {
    format!("{tenant}.nats.v1.person.{person}.{SERVICE}.{METHOD}")
}

fn request(environment: &str) -> Vec<u8> {
    GetEnvironmentInventoryRequest {
        environment_id: environment.to_owned(),
    }
    .encode_to_vec()
}

#[test]
fn admission_requires_the_nats_namespace_and_the_callers_own_inbox() {
    let tenant = KeyPair::new_account().public_key();
    let expected = subject(&tenant, "alice");
    let inbox = format!("_INBOX.{tenant}.person.alice.inventory.nonce");
    let admits = |subject: &str, reply: Option<&str>| {
        Caller::parse_namespaced("nats", SERVICE, METHOD, RequestMetadata { subject, reply }).is_some()
    };
    assert!(admits(&expected, Some(&inbox)));
    assert!(!admits(&expected, None));
    assert!(!admits(
        &expected.replace(".nats.v1.", ".model_access.v1."),
        Some(&inbox)
    ));
    for reply in [
        inbox.replace("alice", "bob"),
        inbox.replace(&tenant, &KeyPair::new_account().public_key()),
        expected.clone(),
    ] {
        assert!(!admits(&expected, Some(&reply)));
    }
}

#[test]
fn configuration_validation_refuses_ambiguous_environment_ids_and_non_loopback_http() {
    assert!(validate_environment_id("production-eu"));
    for value in ["", "a.b", "a*", "a>", "a b", &"x".repeat(257)] {
        assert!(!validate_environment_id(value), "{value:?}");
    }
    assert!(validate_monitoring_url("http://127.0.0.1:8222/").is_some());
    assert!(validate_monitoring_url("https://nats.example/").is_some());
    for value in [
        "http://nats.example/",
        "https://user:pass@nats.example/",
        "https://nats.example/monitoring/",
        "https://nats.example/?token=secret",
        "https://nats.example/#fragment",
        "ftp://nats.example/",
    ] {
        assert!(validate_monitoring_url(value).is_none(), "{value}");
    }
}

struct Monitoring {
    server_id: String,
    detail_server_id: RwLock<String>,
    fail: AtomicBool,
}

impl Monitoring {
    fn varz(&self) -> Value {
        json!({
            "server_id": self.server_id,
            "trusted_operators_jwt": ["raw-operator-jwt-not-for-the-browser"],
            "trusted_operators_claim": [{
                "sub": "OPERATORPUBLICKEY",
                "iss": "OPERATORPUBLICKEY",
                "name": "Main operator",
                "exp": 2_000_000_000,
                "nats": {"public_key": "OPERATORPUBLICKEY"}
            }]
        })
    }

    fn accountz(&self, account: Option<&str>) -> Value {
        match account {
            None => json!({
                "server_id": self.server_id,
                "accounts": ["PLATFORMACCOUNT"]
            }),
            Some("PLATFORMACCOUNT") => json!({
                "server_id": *self.detail_server_id.read().unwrap(),
                "account_detail": {
                    "account_name": "PLATFORMACCOUNT",
                    "name_tag": "platform",
                    "is_system": true,
                    "expired": false,
                    "complete": true,
                    "jetstream_enabled": true,
                    "leafnode_connections": 1,
                    "client_connections": 2,
                    "subscriptions": 3,
                    "jwt": "raw-account-jwt-not-for-the-browser"
                }
            }),
            Some(_) => json!({"server_id": *self.detail_server_id.read().unwrap()}),
        }
    }

    fn leafz(&self) -> Value {
        json!({
            "server_id": self.server_id,
            "leafnodes": 1,
            "leafs": [{
                "account": "PLATFORMACCOUNT",
                "name": "leaf-a",
                "is_spoke": true,
                "is_isolated": false,
                "ip": "127.0.0.1",
                "port": 7422,
                "rtt": "1ms",
                "in_msgs": 1,
                "out_msgs": 2,
                "in_bytes": 3,
                "out_bytes": 4,
                "subscriptions": 5,
                "websocket": false,
                "compression": "s2"
            }]
        })
    }
}

async fn monitoring_server() -> (String, Arc<Monitoring>, tokio::task::JoinHandle<()>) {
    let state = Arc::new(Monitoring {
        server_id: "MONITOR1".to_owned(),
        detail_server_id: RwLock::new("MONITOR1".to_owned()),
        fail: AtomicBool::new(false),
    });
    let app_state = state.clone();
    let varz = {
        let state = app_state.clone();
        move || {
            let state = state.clone();
            async move {
                if state.fail.load(Ordering::SeqCst) {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(Value::Null))
                } else {
                    (axum::http::StatusCode::OK, Json(state.varz()))
                }
            }
        }
    };
    let accountz = {
        let state = app_state.clone();
        move |Query(query): Query<HashMap<String, String>>| {
            let state = state.clone();
            async move {
                if state.fail.load(Ordering::SeqCst) {
                    return (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(Value::Null));
                }
                (
                    axum::http::StatusCode::OK,
                    Json(state.accountz(query.get("acc").map(String::as_str))),
                )
            }
        }
    };
    let leafz = {
        let state = app_state.clone();
        move || {
            let state = state.clone();
            async move {
                if state.fail.load(Ordering::SeqCst) {
                    (axum::http::StatusCode::SERVICE_UNAVAILABLE, Json(Value::Null))
                } else {
                    (axum::http::StatusCode::OK, Json(state.leafz()))
                }
            }
        }
    };
    let app = Router::new()
        .route("/varz", get(varz))
        .route("/accountz", get(accountz))
        .route("/leafz", get(leafz))
        .with_state(());
    let listener = TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], 0))).await.unwrap();
    let address = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://127.0.0.1:{}/", address.port()), state, task)
}

async fn inventory(
    server: &JetStreamTestServer,
    tenant: &str,
    person: &str,
    body: Vec<u8>,
) -> Result<GetEnvironmentInventoryResponse, ReplyError> {
    let relay = async_nats::ConnectOptions::new()
        .custom_inbox_prefix(format!("_INBOX.{tenant}.person.{person}"))
        .connect(server.address())
        .await
        .unwrap();
    let reply = relay.request(subject(tenant, person), body.into()).await.unwrap();
    decode_reply(reply.headers.as_ref(), &reply.payload, ContentType::Protobuf)
}

fn assert_fault(result: Result<GetEnvironmentInventoryResponse, ReplyError>, code: Code) {
    let Err(ReplyError::Service(error)) = result else {
        panic!("expected a service fault")
    };
    assert_eq!(error.code().code(), code);
}

fn section_states(response: &GetEnvironmentInventoryResponse) -> Vec<InventorySectionState> {
    [
        response.operators.as_option().unwrap().section.as_option().unwrap(),
        response.accounts.as_option().unwrap().section.as_option().unwrap(),
        response.streams.as_option().unwrap().section.as_option().unwrap(),
        response.consumers.as_option().unwrap().section.as_option().unwrap(),
        response
            .key_value_buckets
            .as_option()
            .unwrap()
            .section
            .as_option()
            .unwrap(),
        response.object_stores.as_option().unwrap().section.as_option().unwrap(),
        response.leaf_nodes.as_option().unwrap().section.as_option().unwrap(),
    ]
    .into_iter()
    .map(inventory_section_state)
    .collect()
}

fn inventory_section_state(section: &InventorySection) -> InventorySectionState {
    section.state.as_known().unwrap()
}

#[tokio::test]
async fn inventory_is_live_redacted_and_bound_to_the_configured_reader() {
    let tenant = KeyPair::new_account().public_key();
    let server = JetStreamTestServer::start().await;
    let client = server.client().await;
    let js = jetstream::new(client.clone());
    js.create_stream(jetstream::stream::Config {
        name: "TEST".to_owned(),
        subjects: vec!["test.>".to_owned()],
        ..Default::default()
    })
    .await
    .unwrap();
    js.get_stream("TEST")
        .await
        .unwrap()
        .create_consumer(jetstream::consumer::pull::Config {
            durable_name: Some("reader".to_owned()),
            ..Default::default()
        })
        .await
        .unwrap();
    js.create_key_value(jetstream::kv::Config {
        bucket: "CONFIG".to_owned(),
        ..Default::default()
    })
    .await
    .unwrap();
    js.create_object_store(jetstream::object_store::Config {
        bucket: "FILES".to_owned(),
        ..Default::default()
    })
    .await
    .unwrap();

    let (monitoring_url, monitor, monitoring_task) = monitoring_server().await;
    let access = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(
        access.path(),
        format!(
            "environment = {{ environment_id = 'production', monitoring_url = '{monitoring_url}' }}\n[[readers]]\ntenant = '{tenant}'\nperson = 'alice'\n"
        ),
    )
    .unwrap();
    let service = serve(&client, access.path().to_owned()).await.unwrap();
    let query = request("production");
    let result = inventory(&server, &tenant, "alice", query.clone()).await.unwrap();

    assert!(matches_inventory(
        &GetEnvironmentInventoryRequest {
            environment_id: "production".to_owned(),
        },
        &result
    ));
    assert_eq!(
        result.health.as_option().unwrap().state.as_known().unwrap(),
        EnvironmentHealthState::Healthy
    );
    assert_eq!(
        section_states(&result),
        vec![
            InventorySectionState::ObservedRedacted,
            InventorySectionState::ObservedRedacted,
            InventorySectionState::Observed,
            InventorySectionState::Observed,
            InventorySectionState::Observed,
            InventorySectionState::Observed,
            InventorySectionState::Observed,
        ]
    );
    assert_eq!(
        result.operators.as_option().unwrap().operators,
        vec![Operator {
            public_key: "OPERATORPUBLICKEY".to_owned(),
            name: Some("Main operator".to_owned()),
            issuer: Some("OPERATORPUBLICKEY".to_owned()),
            expires_at_unix_seconds: Some(2_000_000_000),
        }]
    );
    assert_eq!(
        result.accounts.as_option().unwrap().accounts,
        vec![Account {
            account_id: "PLATFORMACCOUNT".to_owned(),
            name: Some("platform".to_owned()),
            is_system: true,
            expired: false,
            complete: true,
            jetstream_enabled: true,
            leafnode_connections: 1,
            client_connections: 2,
            subscriptions: 3,
        }]
    );
    let stream_names: Vec<_> = result
        .streams
        .as_option()
        .unwrap()
        .streams
        .iter()
        .map(|stream| stream.name.as_str())
        .collect();
    assert_eq!(stream_names, ["AUDIT", "KV_CONFIG", "OBJ_FILES", "TEST"]);
    assert_eq!(
        result
            .consumers
            .as_option()
            .unwrap()
            .consumers
            .iter()
            .map(|consumer| (consumer.stream_name.as_str(), consumer.name.as_str()))
            .collect::<Vec<_>>(),
        vec![("TEST", "reader")]
    );
    assert_eq!(result.key_value_buckets.as_option().unwrap().buckets.len(), 1);
    assert_eq!(result.object_stores.as_option().unwrap().object_stores.len(), 1);
    assert_eq!(result.leaf_nodes.as_option().unwrap().leaf_nodes.len(), 1);
    let encoded = serde_json::to_string(&result).unwrap();
    assert!(!encoded.contains("raw-operator-jwt-not-for-the-browser"));
    assert!(!encoded.contains("raw-account-jwt-not-for-the-browser"));
    assert!(!encoded.to_lowercase().contains("seed"));

    assert_fault(
        inventory(&server, &tenant, "bob", query.clone()).await,
        Code::PERMISSION_DENIED,
    );
    assert_fault(
        inventory(&server, &KeyPair::new_account().public_key(), "alice", query.clone()).await,
        Code::PERMISSION_DENIED,
    );
    assert_fault(
        inventory(&server, &tenant, "alice", request("other")).await,
        Code::PERMISSION_DENIED,
    );
    assert_fault(
        inventory(&server, &tenant, "alice", vec![255]).await,
        Code::INVALID_ARGUMENT,
    );
    assert_fault(
        inventory(&server, &tenant, "alice", request("a.b")).await,
        Code::INVALID_ARGUMENT,
    );

    *monitor.detail_server_id.write().unwrap() = "OTHER1".to_owned();
    let stale = inventory(&server, &tenant, "alice", query.clone()).await.unwrap();
    assert_eq!(
        stale.health.as_option().unwrap().state.as_known().unwrap(),
        EnvironmentHealthState::Degraded
    );
    assert_eq!(
        stale
            .accounts
            .as_option()
            .unwrap()
            .section
            .as_option()
            .unwrap()
            .state
            .as_known()
            .unwrap(),
        InventorySectionState::Stale
    );

    monitor.fail.store(true, Ordering::SeqCst);
    let unavailable = inventory(&server, &tenant, "alice", query).await.unwrap();
    assert_eq!(
        unavailable.health.as_option().unwrap().state.as_known().unwrap(),
        EnvironmentHealthState::Degraded
    );
    for section in [
        unavailable.operators.as_option().unwrap().section.as_option().unwrap(),
        unavailable.accounts.as_option().unwrap().section.as_option().unwrap(),
        unavailable.leaf_nodes.as_option().unwrap().section.as_option().unwrap(),
    ] {
        assert_eq!(section.state.as_known().unwrap(), InventorySectionState::Unavailable);
    }
    assert_eq!(
        unavailable
            .streams
            .as_option()
            .unwrap()
            .section
            .as_option()
            .unwrap()
            .state
            .as_known()
            .unwrap(),
        InventorySectionState::Observed
    );

    service.stop().await.unwrap();
    monitoring_task.abort();
}
