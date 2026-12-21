//! Local backend parity: capability flags, typed rejection, durable timers,
//! and the configurable payload limit.

use std::sync::Arc;
use std::time::Duration;

use durable_nats_sdk::error::{ClientError, PayloadLimitKind};
use durable_nats_sdk::local_network::{
    LocalCapability, LocalNetwork, LocalNetworkCapabilities, LocalUnsupportedOperationError,
    MockClock, DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES,
};
use durable_nats_sdk::network::{Network, Transport};
use durable_nats_sdk::promises::{CreateOptions, PromiseClient};
use durable_nats_sdk::wire::{Value, VERSION};
use futures::StreamExt;
use serde_json::{json, Value as JsonValue};

fn request(kind: &str, data: JsonValue) -> String {
    json!({
        "kind": kind,
        "head": { "corrId": "", "version": VERSION },
        "data": data,
    })
    .to_string()
}

fn transport(network: Arc<LocalNetwork>) -> Arc<Transport> {
    Arc::new(Transport::new(network, "parity"))
}

#[test]
fn reports_the_explicit_capability_flags() {
    let network = LocalNetwork::new();
    assert_eq!(
        network.capabilities(),
        LocalNetworkCapabilities {
            durable_timers: true,
            task_heartbeat: true,
            promise_settlement_sequence: true,
            task_attempt: true,
            task_retry_accounting: false,
            task_search: false,
            schedule_execution: true,
            engine_discovery: true,
            payload_limit: true,
        }
    );
    for capability in LocalCapability::ALL {
        assert_eq!(
            network.capabilities().supports(capability),
            !matches!(
                capability,
                LocalCapability::TaskSearch | LocalCapability::TaskRetryAccounting
            ),
            "{capability}"
        );
    }
}

#[test]
fn disabling_the_payload_limit_reports_the_capability_gap() {
    let network = LocalNetwork::new().with_payload_limit(None);
    assert!(!network.capabilities().payload_limit);
    assert!(LocalNetwork::new().payload_limit_bytes_for_test() > 0);
}

#[tokio::test]
async fn answers_engine_discovery_with_the_local_capability() {
    let network = LocalNetwork::new();
    let response = network
        .send(request("engine.info", json!({})))
        .await
        .expect("engine.info is implemented locally");
    let response: JsonValue = serde_json::from_str(&response).expect("response json");
    assert_eq!(response["head"]["status"], 200);
    assert!(
        response["data"]["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .any(|capability| capability == "engine.info.v1"),
        "{response}"
    );
}

#[tokio::test]
async fn supports_operation_matches_the_capability_surface() {
    let network = LocalNetwork::new();
    assert!(network.supports_operation("engine.info"));
    assert!(network.supports_operation("promise.create"));
    assert!(!network.supports_operation("task.search"));
    assert!(!network.supports_operation("unknown.operation"));

    let disabled = LocalNetwork::new().with_payload_limit(None);
    assert!(!disabled.capabilities().payload_limit);
}

#[tokio::test]
async fn rejects_an_unknown_operation_with_a_typed_error() {
    let network = LocalNetwork::new();
    let error = network
        .send(request("unknown.operation", json!({})))
        .await
        .expect_err("unknown operations must be rejected");

    match error {
        ClientError::LocalUnsupportedOperation(LocalUnsupportedOperationError {
            operation,
            capability,
            status,
        }) => {
            assert_eq!(operation, "unknown.operation");
            assert_eq!(capability, None);
            assert_eq!(status, 400);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn rejects_task_search_with_the_capability_that_is_missing() {
    let network = LocalNetwork::new();
    let error = network
        .send(request("task.search", json!({})))
        .await
        .expect_err("task.search must be rejected");

    match error {
        ClientError::LocalUnsupportedOperation(LocalUnsupportedOperationError {
            operation,
            capability,
            status,
        }) => {
            assert_eq!(operation, "task.search");
            assert_eq!(capability, Some(LocalCapability::TaskSearch));
            assert_eq!(status, 400);
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[tokio::test]
async fn renews_the_lease_recorded_by_a_local_heartbeat() {
    let (clock, handle) = MockClock::new(1_000);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = transport(network.clone());
    let action = json!({
        "kind": "promise.create",
        "head": { "corrId": "", "version": VERSION },
        "data": {
            "id": "heartbeat-task",
            "timeoutAt": 100_000,
            "param": {},
            "tags": { "workflow:fn": "wf", "workflow:target": "workers.g" },
        },
    });
    let created = transport
        .send(
            "task.create",
            json!({ "pid": "pid", "ttl": 5_000, "action": action }),
        )
        .await
        .expect("task.create");
    let version = created.data["task"]["version"].as_i64().unwrap() as i32;
    assert_eq!(
        network
            .__task_lease_expires_at_for_test("heartbeat-task")
            .await,
        Some(6_000)
    );

    handle.advance_to_ms(2_000);
    transport
        .send(
            "task.heartbeat",
            json!({ "pid": "pid", "tasks": [{ "id": "heartbeat-task", "version": version }] }),
        )
        .await
        .expect("heartbeat");
    assert_eq!(
        network
            .__task_lease_expires_at_for_test("heartbeat-task")
            .await,
        Some(7_000)
    );

    transport
        .send(
            "task.heartbeat",
            json!({ "pid": "pid", "tasks": [{ "id": "heartbeat-task", "version": version + 1 }] }),
        )
        .await
        .expect("heartbeat with wrong version");
    assert_eq!(
        network
            .__task_lease_expires_at_for_test("heartbeat-task")
            .await,
        Some(7_000)
    );
}

#[tokio::test]
async fn settles_a_timer_from_the_controllable_clock_without_a_request() {
    let (clock, handle) = MockClock::new(1_000_000);
    let network = Arc::new(LocalNetwork::with_clock(Arc::new(clock)));
    let transport = transport(network.clone());
    let promises = PromiseClient::new(transport);

    promises
        .create(CreateOptions::new("timer", 1_005_000).tag("workflow:timer", "true"))
        .await
        .expect("create timer");
    promises
        .create(CreateOptions::new("ordinary", 1_000_100))
        .await
        .expect("create ordinary");

    handle.advance_to_ms(1_004_999);
    tokio::time::sleep(Duration::from_millis(20)).await;
    assert_eq!(
        network
            .__promise_for_test("timer")
            .await
            .expect("timer")
            .state,
        "pending"
    );

    handle.advance_to_ms(1_005_000);
    tokio::time::sleep(Duration::from_millis(20)).await;

    let timer = network.__promise_for_test("timer").await.expect("timer");
    assert_eq!(timer.state, "resolved");
    assert_eq!(timer.settled_at, Some(1_005_000));
    let ordinary = network
        .__promise_for_test("ordinary")
        .await
        .expect("ordinary");
    assert_eq!(ordinary.state, "rejected_timedout");
}

#[tokio::test]
async fn rejects_a_write_with_the_engine_status_and_leaves_no_partial_state() {
    let network = Arc::new(LocalNetwork::new().with_payload_limit(Some(600)));
    let transport = transport(network.clone());
    let promises = PromiseClient::new(transport);

    promises
        .create(CreateOptions::new("small", i64::MAX).param(Value {
            headers: None,
            data: Some("x".repeat(20)),
        }))
        .await
        .expect("small write");

    let error = match promises
        .create(CreateOptions::new("large", i64::MAX).param(Value {
            headers: None,
            data: Some("y".repeat(2_000)),
        }))
        .await
    {
        Ok(_) => panic!("large write must be rejected"),
        Err(error) => error,
    };
    match error {
        ClientError::PayloadTooLarge {
            observed,
            limit,
            kind,
            ..
        } => {
            assert_eq!(limit, 600);
            assert!(observed.is_some_and(|size| size > 600), "{observed:?}");
            assert_eq!(kind, PayloadLimitKind::State);
        }
        other => panic!("unexpected error: {other:?}"),
    }

    let missing = promises
        .get("large")
        .await
        .expect_err("large must not exist");
    assert!(matches!(
        missing,
        ClientError::ServerError { code: 404, .. }
    ));
}

#[tokio::test]
async fn does_not_emit_listener_traffic_for_a_write_rejected_by_the_limit() {
    let network = Arc::new(LocalNetwork::new().with_payload_limit(Some(1_000)));
    let transport = transport(network.clone());
    let promises = PromiseClient::new(transport.clone());
    promises
        .create(CreateOptions::new("approval", i64::MAX).tag("workflow:external", "true"))
        .await
        .expect("create approval");
    transport
        .send(
            "promise.register_listener",
            json!({ "awaited": "approval", "address": "unblock" }),
        )
        .await
        .expect("register listener");
    let mut messages = network.subscribe("unblock").await.expect("subscribe");

    let error = promises
        .resolve(
            "approval",
            Value {
                headers: None,
                data: Some("z".repeat(2_000)),
            },
        )
        .await
        .expect_err("oversized settlement must be rejected");
    assert!(matches!(
        error,
        ClientError::PayloadTooLarge {
            kind: PayloadLimitKind::State,
            ..
        }
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), messages.next())
            .await
            .is_err(),
        "rejected settlement must not emit listener traffic"
    );
    assert_eq!(
        promises.get("approval").await.expect("approval").state,
        "pending"
    );
}

#[test]
fn default_payload_limit_matches_the_engine_budget() {
    assert_eq!(DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES, 1_048_320);
    assert_eq!(
        LocalNetwork::new().payload_limit_bytes_for_test(),
        DEFAULT_LOCAL_PAYLOAD_LIMIT_BYTES
    );
}
