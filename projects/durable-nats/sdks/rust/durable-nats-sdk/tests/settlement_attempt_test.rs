//! Settlement sequence and task attempt coverage for the wire records and
//! the in-process backend.

use std::time::{SystemTime, UNIX_EPOCH};

use durable_nats_sdk::connect_network::build_response_data;
use durable_nats_sdk::local_network::LocalNetwork;
use durable_nats_sdk::network::Network;
use durable_nats_sdk::wire::{DurablePromise, Task, VERSION};
use serde_json::{json, Value};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

fn head(kind: &str) -> Value {
    json!({ "corrId": format!("{kind}-cid"), "version": VERSION })
}

async fn send(net: &LocalNetwork, request: Value) -> Value {
    let raw = serde_json::to_string(&request).unwrap();
    let response = net.send(raw).await.unwrap();
    serde_json::from_str(&response).unwrap()
}

async fn create_promise(net: &LocalNetwork, id: &str, timeout_at: i64) -> Value {
    let response = send(
        net,
        json!({
            "kind": "promise.create",
            "head": head("promise.create"),
            "data": { "id": id, "timeoutAt": timeout_at, "param": {}, "tags": {} }
        }),
    )
    .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    response
}

async fn create_targeted(net: &LocalNetwork, id: &str) -> Value {
    let response = send(
        net,
        json!({
            "kind": "promise.create",
            "head": head("promise.create"),
            "data": {
                "id": id,
                "timeoutAt": i64::MAX,
                "param": {},
                "tags": { "workflow:target": "nats://workers/main" }
            }
        }),
    )
    .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    response
}

async fn create_external(net: &LocalNetwork, id: &str) {
    let response = send(
        net,
        json!({
            "kind": "promise.create",
            "head": head("promise.create"),
            "data": {
                "id": id,
                "timeoutAt": i64::MAX,
                "param": {},
                "tags": { "workflow:external": "true" }
            }
        }),
    )
    .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
}

async fn get_promise(net: &LocalNetwork, id: &str) -> Value {
    let response = send(
        net,
        json!({
            "kind": "promise.get",
            "head": head("promise.get"),
            "data": { "id": id }
        }),
    )
    .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["promise"].clone()
}

async fn get_task(net: &LocalNetwork, id: &str) -> Value {
    let response = send(
        net,
        json!({
            "kind": "task.get",
            "head": head("task.get"),
            "data": { "id": id }
        }),
    )
    .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["task"].clone()
}

async fn settle(net: &LocalNetwork, id: &str, state: &str) -> Value {
    let response = send(
        net,
        json!({
            "kind": "promise.settle",
            "head": head("promise.settle"),
            "data": { "id": id, "state": state, "value": {} }
        }),
    )
    .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["promise"].clone()
}

async fn acquire_as(net: &LocalNetwork, id: &str, version: i32, ttl: i64, pid: &str) -> Value {
    let response = send(
        net,
        json!({
            "kind": "task.acquire",
            "head": head("task.acquire"),
            "data": { "id": id, "version": version, "pid": pid, "ttl": ttl }
        }),
    )
    .await;
    response
}

async fn acquire(net: &LocalNetwork, id: &str, version: i32, ttl: i64) -> Value {
    acquire_as(net, id, version, ttl, "worker-1").await
}

async fn release(net: &LocalNetwork, id: &str, version: i32) {
    let response = send(
        net,
        json!({
            "kind": "task.release",
            "head": head("task.release"),
            "data": { "id": id, "version": version }
        }),
    )
    .await;
    assert_eq!(response["head"]["status"], 200, "{response}");
}

fn task_create_request(id: &str, timeout_at: i64) -> Value {
    json!({
        "kind": "task.create",
        "head": head("task.create"),
        "data": {
            "pid": "worker-1",
            "ttl": 5_000,
            "action": {
                "kind": "promise.create",
                "head": { "corrId": "action", "version": VERSION },
                "data": {
                    "id": id,
                    "timeoutAt": timeout_at,
                    "param": {},
                    "tags": { "workflow:target": "nats://workers/main" }
                }
            }
        }
    })
}

// ─── Wire records ────────────────────────────────────────────────────────────

#[test]
fn records_without_the_optional_fields_keep_them_absent() {
    let promise: DurablePromise = serde_json::from_value(json!({
        "id": "p",
        "state": "resolved",
        "param": {},
        "value": {},
        "tags": {},
        "timeoutAt": 1,
        "createdAt": 1,
        "settledAt": 1
    }))
    .unwrap();
    assert_eq!(promise.settlement_seq, None);
    let wire = serde_json::to_value(&promise).unwrap();
    assert!(wire.get("settlementSeq").is_none());

    let task: Task = serde_json::from_value(json!({
        "id": "t",
        "state": "acquired",
        "version": 1,
        "resumes": []
    }))
    .unwrap();
    assert_eq!(task.attempt, None);
    let wire = serde_json::to_value(&task).unwrap();
    assert!(wire.get("attempt").is_none());
}

#[test]
fn wire_record_vectors_match_the_rust_reader() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../conformance/wire_vectors.json");
    let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();

    for case in fixture["recordVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        let action = case["engine"]["action"].as_str().unwrap();

        match case["record"].as_str().unwrap() {
            "promise" => {
                let decoded = serde_json::from_value::<DurablePromise>(case["json"].clone());
                if action == "reject" {
                    assert!(decoded.is_err(), "{id}");
                    continue;
                }
                let field = case["engine"]["field"].as_str().unwrap();
                let expected = &case["engine"]["value"];
                let promise = decoded.unwrap();
                assert_eq!(field, "settlementSeq", "{id}");
                assert_eq!(promise.settlement_seq, expected.as_u64(), "{id}");
                let encoded = serde_json::to_value(&promise).unwrap();
                if expected.is_null() {
                    assert!(encoded.get("settlementSeq").is_none(), "{id}");
                } else {
                    assert_eq!(encoded["settlementSeq"], *expected, "{id}");
                }
            }
            "task" => {
                let decoded = serde_json::from_value::<Task>(case["json"].clone());
                let field = case["engine"]["field"].as_str();
                let known = field.is_some_and(|field| {
                    matches!(
                        field,
                        "attempt" | "attemptCount" | "policyId" | "failureClass" | "nextRetryAt"
                    )
                });
                if !known && field.is_some() {
                    continue;
                }
                if field.is_none() && id.starts_with("task-parking-") {
                    continue;
                }
                if action == "reject" {
                    assert!(decoded.is_err(), "{id}");
                    continue;
                }
                let task = decoded.unwrap();
                let Some(field) = field else {
                    continue;
                };
                let expected = &case["engine"]["value"];
                match field {
                    "attempt" => assert_eq!(task.attempt, expected.as_u64(), "{id}"),
                    "attemptCount" => {
                        assert_eq!(task.attempt_count, expected.as_u64(), "{id}")
                    }
                    "policyId" => assert_eq!(
                        task.policy_id.as_ref().map(|policy| policy.as_str()),
                        expected.as_str(),
                        "{id}"
                    ),
                    "failureClass" => assert_eq!(
                        task.failure_class.map(|class| class.as_str()),
                        expected.as_str(),
                        "{id}"
                    ),
                    "nextRetryAt" => {
                        assert_eq!(task.next_retry_at, expected.as_i64(), "{id}")
                    }
                    _ => unreachable!("field was checked above"),
                }
                let encoded = serde_json::to_value(&task).unwrap();
                if expected.is_null() {
                    assert!(encoded.get(field).is_none(), "{id}");
                } else {
                    assert_eq!(encoded[field], *expected, "{id}");
                }
            }
            other => panic!("unknown record {other}"),
        }
    }
}

#[test]
fn transport_record_vectors_preserve_both_fields_on_both_transports() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../conformance/transport_vectors.json");
    let fixture: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();

    for case in fixture["recordVectors"].as_array().unwrap() {
        let id = case["id"].as_str().unwrap();
        match case["record"].as_str().unwrap() {
            "promise" => {
                let nats: DurablePromise = serde_json::from_value(case["nats"].clone()).unwrap();
                let normalized = build_response_data(
                    "promise.get",
                    "corr",
                    &json!({ "promise": case["http"].clone() }),
                );
                let http: DurablePromise =
                    serde_json::from_value(normalized["promise"].clone()).unwrap();
                assert_eq!(nats.settlement_seq, http.settlement_seq, "{id}");
                let nats_wire = serde_json::to_value(&nats).unwrap();
                let http_wire = serde_json::to_value(&http).unwrap();
                assert_eq!(
                    nats_wire.get("settlementSeq"),
                    case["nats"].get("settlementSeq"),
                    "{id}"
                );
                assert_eq!(
                    http_wire.get("settlementSeq"),
                    case["http"].get("settlementSeq"),
                    "{id}"
                );
            }
            "task" => {
                let nats: Task = serde_json::from_value(case["nats"].clone()).unwrap();
                let http: Task = serde_json::from_value(case["http"].clone()).unwrap();
                assert_eq!(nats.attempt, http.attempt, "{id}");
                assert_eq!(nats.attempt_count, http.attempt_count, "{id}");
                assert_eq!(nats.policy_id, http.policy_id, "{id}");
                assert_eq!(nats.failure_class, http.failure_class, "{id}");
                assert_eq!(nats.next_retry_at, http.next_retry_at, "{id}");
                let nats_wire = serde_json::to_value(&nats).unwrap();
                let http_wire = serde_json::to_value(&http).unwrap();
                for field in [
                    "attempt",
                    "attemptCount",
                    "policyId",
                    "failureClass",
                    "nextRetryAt",
                ] {
                    assert_eq!(nats_wire.get(field), case["nats"].get(field), "{id}");
                    assert_eq!(http_wire.get(field), case["http"].get(field), "{id}");
                }
            }
            other => panic!("unknown record {other}"),
        }
    }
}

#[test]
fn http_response_reconstruction_coerces_the_new_integer_fields() {
    let promise = build_response_data(
        "promise.get",
        "corr",
        &json!({ "promise": {
            "id": "p",
            "state": "resolved",
            "param": {},
            "value": {},
            "tags": {},
            "timeoutAt": "1",
            "createdAt": "1",
            "settledAt": "1",
            "settlementSeq": "7"
        }}),
    );
    assert_eq!(promise["promise"]["settlementSeq"], 7);

    let task = build_response_data(
        "task.acquire",
        "corr",
        &json!({ "task": {
            "id": "t",
            "state": "acquired",
            "version": "1",
            "resumes": [],
            "ttl": "5000",
            "attempt": "3",
            "attemptCount": "2",
            "nextRetryAt": "1700000005000"
        }}),
    );
    assert_eq!(task["task"]["attempt"], 3);
    assert_eq!(task["task"]["attemptCount"], 2);
    assert_eq!(task["task"]["nextRetryAt"], 1_700_000_005_000i64);
}

// ─── Local settlement sequence ───────────────────────────────────────────────

#[tokio::test]
async fn local_settlement_sequence_follows_settlement_order() {
    let net = LocalNetwork::new();
    create_promise(&net, "p1", i64::MAX).await;
    create_promise(&net, "p2", i64::MAX).await;

    assert!(get_promise(&net, "p1").await.get("settlementSeq").is_none());

    let first = settle(&net, "p1", "resolved").await;
    assert_eq!(first["settlementSeq"], 1);
    let second = settle(&net, "p2", "rejected").await;
    assert_eq!(second["settlementSeq"], 2);

    assert_eq!(get_promise(&net, "p1").await["settlementSeq"], 1);
    let again = settle(&net, "p1", "resolved").await;
    assert_eq!(again["settlementSeq"], 1);

    create_promise(&net, "p3", i64::MAX).await;
    let third = settle(&net, "p3", "rejected_canceled").await;
    assert_eq!(third["settlementSeq"], 3);
}

#[tokio::test]
async fn local_settlement_sequence_is_scoped_to_one_origin() {
    let first = LocalNetwork::new();
    let second = LocalNetwork::new();
    create_promise(&first, "shared", i64::MAX).await;
    create_promise(&second, "shared", i64::MAX).await;

    assert_eq!(
        settle(&first, "shared", "resolved").await["settlementSeq"],
        1
    );
    assert_eq!(
        settle(&second, "shared", "resolved").await["settlementSeq"],
        1
    );
}

#[tokio::test]
async fn local_timeouts_assign_sequences_by_timeout_then_id() {
    let net = LocalNetwork::new();
    let now = now_ms();
    for id in ["b", "a", "d", "c"] {
        create_promise(&net, id, now + 500).await;
    }
    create_promise(&net, "early", now + 200).await;

    tokio::time::sleep(std::time::Duration::from_millis(700)).await;
    get_promise(&net, "early").await;

    let expected = [("early", 1), ("a", 2), ("b", 3), ("c", 4), ("d", 5)];
    for (id, seq) in expected {
        assert_eq!(get_promise(&net, id).await["settlementSeq"], seq, "{id}");
    }
}

#[tokio::test]
async fn local_immediately_expired_create_gets_a_sequence() {
    let net = LocalNetwork::new();
    let expired = create_promise(&net, "expired", 0).await;
    assert_eq!(expired["data"]["promise"]["settlementSeq"], 1);

    let later = create_promise(&net, "later", 0).await;
    assert_eq!(later["data"]["promise"]["settlementSeq"], 2);
}

// ─── Local task attempt ──────────────────────────────────────────────────────

#[tokio::test]
async fn local_first_acquisition_starts_attempt_one() {
    let net = LocalNetwork::new();
    create_targeted(&net, "t1").await;

    let task = get_task(&net, "t1").await;
    assert!(task.get("attempt").is_none());

    let response = acquire(&net, "t1", 0, 30_000).await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(response["data"]["task"]["attempt"], 1);
    assert_eq!(get_task(&net, "t1").await["attempt"], 1);
}

#[tokio::test]
async fn local_release_then_acquire_starts_the_next_attempt() {
    let net = LocalNetwork::new();
    create_targeted(&net, "t1").await;

    let acquired = acquire(&net, "t1", 0, 30_000).await;
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    release(&net, "t1", version).await;
    assert_eq!(get_task(&net, "t1").await["attempt"], 1);

    let reacquired = acquire(&net, "t1", version, 30_000).await;
    assert_eq!(reacquired["head"]["status"], 200, "{reacquired}");
    assert_eq!(reacquired["data"]["task"]["attempt"], 2);
}

#[tokio::test]
async fn local_lease_expiry_then_acquire_starts_the_next_attempt() {
    let net = LocalNetwork::new();
    create_targeted(&net, "t1").await;

    let acquired = acquire(&net, "t1", 0, 0).await;
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let expired = get_task(&net, "t1").await;
    assert_eq!(expired["state"], "pending");
    assert_eq!(expired["attempt"], 1);

    let reacquired = acquire(&net, "t1", version, 30_000).await;
    assert_eq!(reacquired["head"]["status"], 200, "{reacquired}");
    assert_eq!(reacquired["data"]["task"]["attempt"], 2);
}

#[tokio::test]
async fn local_attempt_survives_worker_replacement() {
    let net = LocalNetwork::new();
    create_targeted(&net, "t1").await;

    let acquired = acquire_as(&net, "t1", 0, 0, "worker-a").await;
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    assert_eq!(get_task(&net, "t1").await["state"], "pending");

    let replacement = acquire_as(&net, "t1", version, 30_000, "worker-b").await;
    assert_eq!(replacement["head"]["status"], 200, "{replacement}");
    assert_eq!(replacement["data"]["task"]["attempt"], 2);
}

#[tokio::test]
async fn local_heartbeat_renews_the_lease_before_expiry() {
    let net = LocalNetwork::new();
    create_targeted(&net, "t1").await;

    let acquired = acquire(&net, "t1", 0, 200).await;
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;

    let heartbeat = send(
        &net,
        json!({
            "kind": "task.heartbeat",
            "head": head("task.heartbeat"),
            "data": {
                "pid": "worker-1",
                "tasks": [{ "id": "t1", "version": version }]
            }
        }),
    )
    .await;
    assert_eq!(heartbeat["head"]["status"], 200, "{heartbeat}");

    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    let task = get_task(&net, "t1").await;
    assert_eq!(task["state"], "acquired");
    assert_eq!(task["attempt"], 1);
}

#[tokio::test]
async fn local_suspend_resume_keeps_the_same_attempt() {
    let net = LocalNetwork::new();
    create_targeted(&net, "t1").await;
    create_external(&net, "ext").await;

    let acquired = acquire(&net, "t1", 0, 30_000).await;
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;

    let suspended = send(
        &net,
        json!({
            "kind": "task.suspend",
            "head": head("task.suspend"),
            "data": {
                "id": "t1",
                "version": version,
                "actions": [{
                    "kind": "promise.register_callback",
                    "data": { "awaiter": "t1", "awaited": "ext" }
                }]
            }
        }),
    )
    .await;
    assert_eq!(suspended["head"]["status"], 200, "{suspended}");
    assert_eq!(get_task(&net, "t1").await["attempt"], 1);

    settle(&net, "ext", "resolved").await;
    assert_eq!(get_task(&net, "t1").await["state"], "pending");

    let resumed = acquire(&net, "t1", version, 30_000).await;
    assert_eq!(resumed["head"]["status"], 200, "{resumed}");
    assert_eq!(resumed["data"]["task"]["attempt"], 1);
}

#[tokio::test]
async fn local_duplicate_acquire_and_repeated_create_do_not_advance_attempt() {
    let net = LocalNetwork::new();
    create_targeted(&net, "t1").await;

    let acquired = acquire(&net, "t1", 0, 30_000).await;
    assert_eq!(acquired["data"]["task"]["attempt"], 1);

    let duplicate = acquire(&net, "t1", 0, 30_000).await;
    assert_eq!(duplicate["head"]["status"], 409, "{duplicate}");
    assert_eq!(get_task(&net, "t1").await["attempt"], 1);

    let duplicate_create = send(&net, task_create_request("t1", i64::MAX)).await;
    assert_eq!(
        duplicate_create["head"]["status"], 409,
        "{duplicate_create}"
    );
    assert_eq!(get_task(&net, "t1").await["attempt"], 1);
}

#[tokio::test]
async fn local_task_create_reacquire_after_release_starts_the_next_attempt() {
    let net = LocalNetwork::new();
    create_targeted(&net, "t1").await;

    let acquired = acquire(&net, "t1", 0, 30_000).await;
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    release(&net, "t1", version).await;

    let response = send(&net, task_create_request("t1", i64::MAX)).await;
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(response["data"]["task"]["attempt"], 2);
}

#[tokio::test]
async fn local_task_create_already_fulfilled_has_no_attempt() {
    let net = LocalNetwork::new();
    let response = send(&net, task_create_request("done", 0)).await;

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(response["data"]["task"]["state"], "fulfilled");
    assert!(response["data"]["task"].get("attempt").is_none());
    assert_eq!(response["data"]["promise"]["settlementSeq"], 1);
}
