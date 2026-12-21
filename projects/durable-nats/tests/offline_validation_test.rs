//! Offline ports of `edge_validation_test.rs` business/decode validation cases.
//!
//! No NATS server or Docker is required. Every test drives the pure
//! `dispatch` layer directly.

use base64::{engine::general_purpose::STANDARD, Engine};
use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::store::OriginState;
use rand::RngCore;
use serde_json::{json, value::RawValue, Value as JsonValue};

const NOW: i64 = 1_000;

fn fresh_state() -> OriginState {
    OriginState::new("test-origin")
}

fn make_head(corr_id: &str) -> RequestHead {
    RequestHead {
        corr_id: corr_id.to_owned(),
        version: VERSION.to_owned(),
        origin: String::new(),
        debug_time: None,
    }
}

fn make_head_with_origin(corr_id: &str, origin: &str) -> RequestHead {
    RequestHead {
        corr_id: corr_id.to_owned(),
        version: VERSION.to_owned(),
        origin: origin.to_owned(),
        debug_time: None,
    }
}

fn parse_response(bytes: &[u8]) -> JsonValue {
    serde_json::from_slice(bytes).unwrap()
}

fn new_corr_id() -> String {
    let mut b = [0u8; 16];
    rand::thread_rng().fill_bytes(&mut b);
    b.iter().map(|byte| format!("{:02x}", byte)).collect()
}

fn unique_id(prefix: &str) -> String {
    let mut b = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut b);
    let hex: String = b.iter().map(|byte| format!("{:02x}", byte)).collect();
    format!("{prefix}-{hex}")
}

fn far_future() -> i64 {
    NOW + 10 * 365 * 24 * 3600 * 1000_i64
}

fn dispatch_json(state: &mut OriginState, kind: &str, data: JsonValue) -> JsonValue {
    dispatch_json_with_head(state, kind, data, make_head("c1"))
}

fn dispatch_json_with_head(
    state: &mut OriginState,
    kind: &str,
    data: JsonValue,
    head: RequestHead,
) -> JsonValue {
    let req = RawRequest {
        kind: kind.to_owned(),
        head,
        data: RawValue::from_string(data.to_string()).unwrap(),
    };
    let resp = dispatch(state, &req, None, None, NOW, false).unwrap();
    parse_response(&resp)
}

fn dispatch_raw(
    state: &mut OriginState,
    kind: &str,
    raw_data: &str,
    head: RequestHead,
) -> JsonValue {
    let req = RawRequest {
        kind: kind.to_owned(),
        head,
        data: RawValue::from_string(raw_data.to_owned()).unwrap(),
    };
    let resp = dispatch(state, &req, None, None, NOW, false).unwrap();
    parse_response(&resp)
}

fn assert_status(resp: &JsonValue, expected: i64, ctx: &str) {
    let status = resp["head"]["status"]
        .as_i64()
        .unwrap_or_else(|| panic!("{ctx}: head.status missing in reply: {resp}"));
    assert_eq!(
        status, expected,
        "{ctx}: want {expected}, got {status}; reply: {resp}"
    );
}

fn make_task_create_data(
    promise_id: &str,
    target: &str,
    origin: &str,
    pid: &str,
    ttl: i64,
) -> JsonValue {
    json!({
        "pid": pid,
        "ttl": ttl,
        "action": {
            "kind": "promise.create",
            "head": { "corrId": new_corr_id(), "version": VERSION },
            "data": {
                "id": promise_id,
                "timeoutAt": far_future(),
                "param": {},
                "tags": {
                    "workflow:target": target,
                    "workflow:origin": origin
                }
            }
        }
    })
}

fn make_task_fence_data(promise_id: &str, version: i64, fence_promise_id: &str) -> JsonValue {
    json!({
        "id": promise_id,
        "version": version,
        "action": {
            "kind": "promise.create",
            "head": { "corrId": new_corr_id(), "version": VERSION },
            "data": {
                "id": fence_promise_id,
                "timeoutAt": far_future(),
                "param": {},
                "tags": {}
            }
        }
    })
}

// ---- Group A: malformed input (400 via decode/validate) ----

#[test]
fn unknown_kind_rejected() {
    let mut state = fresh_state();
    let resp = dispatch_json(&mut state, "foo.bar", json!({}));
    assert_status(&resp, 400, "A-5 unknown_kind_rejected");
}

#[test]
fn task_create_rejects_wrong_nested_action_kind_without_creating_work() {
    for kind in ["promise.get", "unknown.action"] {
        let mut state = fresh_state();
        let before = serde_json::to_value(&state).unwrap();
        let mut data = make_task_create_data("task", "nats://worker", "test-origin", "w", 5_000);
        data["action"]["kind"] = json!(kind);

        let resp = dispatch_json(&mut state, "task.create", data);

        assert_status(&resp, 400, "task.create action kind");
        assert_eq!(serde_json::to_value(&state).unwrap(), before);
    }
}

#[test]
fn task_fulfill_rejects_wrong_nested_action_kind_without_settling_work() {
    for kind in ["promise.create", "unknown.action"] {
        let mut state = fresh_state();
        let created = dispatch_json(
            &mut state,
            "task.create",
            make_task_create_data("task", "nats://worker", "test-origin", "w", 5_000),
        );
        assert_status(&created, 200, "task.fulfill setup");
        let before = serde_json::to_value(&state).unwrap();

        let resp = dispatch_json(
            &mut state,
            "task.fulfill",
            json!({
                "id": "task", "version": created["data"]["task"]["version"],
                "action": {"kind": kind, "data": {"id": "task", "state": "resolved", "value": {}}}
            }),
        );

        assert_status(&resp, 400, "task.fulfill action kind");
        assert_eq!(serde_json::to_value(&state).unwrap(), before);
    }
}

#[test]
fn task_suspend_rejects_wrong_nested_action_kind_without_registering_callbacks() {
    for kind in ["promise.get", "unknown.action"] {
        let mut state = fresh_state();
        let created = dispatch_json(
            &mut state,
            "task.create",
            make_task_create_data("task", "nats://worker", "test-origin", "w", 5_000),
        );
        assert_status(&created, 200, "task.suspend setup");
        let awaited = dispatch_json(
            &mut state,
            "promise.create",
            json!({"id": "awaited", "timeoutAt": far_future(), "tags": {"workflow:external": "true"}}),
        );
        assert_status(&awaited, 200, "task.suspend awaited setup");
        let before = serde_json::to_value(&state).unwrap();

        let resp = dispatch_json(
            &mut state,
            "task.suspend",
            json!({
                "id": "task", "version": created["data"]["task"]["version"],
                "actions": [{"kind": kind, "data": {"awaited": "awaited", "awaiter": "task"}}]
            }),
        );

        assert_status(&resp, 400, "task.suspend action kind");
        assert_eq!(serde_json::to_value(&state).unwrap(), before);
    }
}

#[test]
fn promise_id_with_null_byte_rejected() {
    let mut state = fresh_state();
    let resp = dispatch_json(
        &mut state,
        "promise.create",
        json!({
            "id": "bad\x00id",
            "timeoutAt": far_future(),
            "param": {},
            "tags": {},
        }),
    );
    assert_status(&resp, 400, "A-6 promise_id_with_null_byte_rejected");
}

#[test]
fn negative_timeout_at_rejected() {
    let mut state = fresh_state();
    let resp = dispatch_json(
        &mut state,
        "promise.create",
        json!({
            "id": unique_id("p"),
            "timeoutAt": -1_i64,
            "param": {},
            "tags": {},
        }),
    );
    assert_status(&resp, 400, "A-7 negative_timeout_at_rejected");
}

#[test]
fn settle_with_unknown_state_rejected() {
    let mut state = fresh_state();
    let promise_id = unique_id("p");
    dispatch_json(
        &mut state,
        "promise.create",
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    let resp = dispatch_json(
        &mut state,
        "promise.settle",
        json!({
            "id": promise_id,
            "state": "broken",
            "value": {},
        }),
    );
    assert_status(&resp, 400, "A-8 settle_with_unknown_state_rejected");
}

#[test]
fn tags_null_rejected() {
    let mut state = fresh_state();
    let id = unique_id("p");
    let raw = format!(
        r#"{{"id":"{id}","timeoutAt":{},"param":{{}},"tags":null}}"#,
        far_future()
    );
    let resp = dispatch_raw(&mut state, "promise.create", &raw, make_head("c1"));
    assert_status(&resp, 400, "A-9 tags_null_rejected");
}

#[test]
fn value_null_rejected() {
    let mut state = fresh_state();
    let id = unique_id("p");
    let raw = format!(
        r#"{{"id":"{id}","timeoutAt":{},"param":null,"tags":{{}}}}"#,
        far_future()
    );
    let resp = dispatch_raw(&mut state, "promise.create", &raw, make_head("c1"));
    assert_status(&resp, 400, "A-10 value_null_rejected");
}

// ---- Group B: business-rule rejections ----

#[test]
fn register_callback_awaiter_equals_awaited_rejected() {
    let mut state = fresh_state();
    let same_id = unique_id("p");
    let resp = dispatch_json(
        &mut state,
        "promise.register_callback",
        json!({ "awaiter": same_id, "awaited": same_id }),
    );
    assert_status(
        &resp,
        400,
        "B-11 register_callback_awaiter_equals_awaited_rejected",
    );
}

#[test]
fn register_callback_awaiter_no_target_rejected() {
    let mut state = fresh_state();
    let awaiter_id = unique_id("awaiter");
    let awaited_id = unique_id("awaited");

    dispatch_json(
        &mut state,
        "promise.create",
        json!({ "id": awaiter_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    dispatch_json(
        &mut state,
        "promise.create",
        json!({
            "id": awaited_id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": { "workflow:external": "true" }
        }),
    );

    let resp = dispatch_json(
        &mut state,
        "promise.register_callback",
        json!({ "awaiter": awaiter_id, "awaited": awaited_id }),
    );
    assert_status(
        &resp,
        422,
        "B-12 register_callback_awaiter_no_target_rejected",
    );
}

#[test]
fn register_callback_awaiter_not_found() {
    let mut state = fresh_state();
    let awaited_id = unique_id("awaited");

    dispatch_json(
        &mut state,
        "promise.create",
        json!({
            "id": awaited_id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": { "workflow:external": "true" }
        }),
    );

    let resp = dispatch_json(
        &mut state,
        "promise.register_callback",
        json!({ "awaiter": unique_id("nonexistent"), "awaited": awaited_id }),
    );
    assert_status(&resp, 422, "B-13 register_callback_awaiter_not_found");
}

#[test]
fn register_callback_awaited_not_found() {
    let mut state = fresh_state();
    let awaiter_id = unique_id("awaiter");

    dispatch_json(
        &mut state,
        "promise.create",
        json!({
            "id": awaiter_id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": { "workflow:target": "nats://worker" },
        }),
    );

    let resp = dispatch_json(
        &mut state,
        "promise.register_callback",
        json!({ "awaiter": awaiter_id, "awaited": unique_id("nonexistent") }),
    );
    assert_status(&resp, 404, "B-14 register_callback_awaited_not_found");
}

#[test]
fn task_create_action_id_becomes_task_id() {
    let mut state = fresh_state();
    let origin = unique_id("b15");
    let promise_id = unique_id("task-promise");

    let resp = dispatch_json_with_head(
        &mut state,
        "task.create",
        make_task_create_data(&promise_id, "nats://worker", &origin, "worker-1", 60_000),
        make_head_with_origin("c1", &origin),
    );
    assert_status(&resp, 200, "B-15 task_create_action_id_must_match");
    let task_id = resp["data"]["task"]["id"].as_str().unwrap_or("");
    assert_eq!(
        task_id, promise_id,
        "B-15: task.id must equal action.data.id (promise id), got {task_id}"
    );
}

#[test]
fn task_fence_action_id_must_differ() {
    let mut state = fresh_state();
    let origin = unique_id("b16");
    let promise_id = unique_id("fence-p");

    let create = dispatch_json_with_head(
        &mut state,
        "task.create",
        make_task_create_data(&promise_id, "nats://worker", &origin, "w1", 60_000),
        make_head_with_origin("c1", &origin),
    );
    assert_status(&create, 200, "B-16 task.create");
    let version = create["data"]["task"]["version"].as_i64().unwrap_or(0);

    let resp = dispatch_json_with_head(
        &mut state,
        "task.fence",
        make_task_fence_data(&promise_id, version, &promise_id),
        make_head_with_origin("c1", &origin),
    );
    assert_status(&resp, 400, "B-16 task_fence_action_id_must_differ");
}

#[test]
fn task_suspend_awaited_not_found_returns_422() {
    let mut state = fresh_state();
    let origin = unique_id("b17");
    let promise_id = unique_id("suspend-p");

    let create = dispatch_json_with_head(
        &mut state,
        "task.create",
        make_task_create_data(&promise_id, "nats://worker", &origin, "w1", 60_000),
        make_head_with_origin("c1", &origin),
    );
    assert_status(&create, 200, "B-17 task.create");
    let version = create["data"]["task"]["version"].as_i64().unwrap_or(0);
    let nonexistent_awaited = unique_id("ghost");

    let resp = dispatch_json_with_head(
        &mut state,
        "task.suspend",
        json!({
            "id": promise_id,
            "version": version,
            "actions": [{
                "kind": "promise.register_callback",
                "head": { "corrId": new_corr_id(), "version": VERSION },
                "data": {
                    "awaiter": promise_id,
                    "awaited": nonexistent_awaited,
                }
            }]
        }),
        make_head_with_origin("c1", &origin),
    );
    assert_status(
        &resp,
        422,
        "B-17 task_suspend_awaited_not_found_returns_422",
    );
}

#[test]
fn task_heartbeat_empty_tasks_returns_200() {
    let mut state = fresh_state();
    let resp = dispatch_json(
        &mut state,
        "task.heartbeat",
        json!({ "pid": "worker-1", "tasks": [] }),
    );
    assert_status(&resp, 200, "B-18 task_heartbeat_empty_tasks_returns_200");
}

// ---- Group C: idempotency ----

#[test]
fn promise_create_twice_same_id_returns_existing() {
    let mut state = fresh_state();
    let promise_id = unique_id("p");
    let body = json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} });

    let r1 = dispatch_json(&mut state, "promise.create", body.clone());
    assert_status(&r1, 200, "C-19 first create");
    let created_at_1 = r1["data"]["promise"]["createdAt"].as_i64().unwrap();

    let r2 = dispatch_json(&mut state, "promise.create", body);
    assert_status(&r2, 200, "C-19 second create");
    let created_at_2 = r2["data"]["promise"]["createdAt"].as_i64().unwrap();

    assert_eq!(
        created_at_1, created_at_2,
        "C-19: second create must return existing promise with same createdAt"
    );
    assert_eq!(
        r1["data"]["promise"]["id"], r2["data"]["promise"]["id"],
        "C-19: promise id must be identical"
    );
}

#[test]
fn promise_settle_twice_idempotent() {
    let mut state = fresh_state();
    let promise_id = unique_id("p");

    dispatch_json(
        &mut state,
        "promise.create",
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );

    let settle = json!({ "id": promise_id, "state": "resolved", "value": {} });
    let r1 = dispatch_json(&mut state, "promise.settle", settle.clone());
    assert_status(&r1, 200, "C-20 first settle");
    assert_eq!(r1["data"]["promise"]["state"], "resolved");

    let r2 = dispatch_json(&mut state, "promise.settle", settle);
    assert_status(&r2, 200, "C-20 second settle idempotent");
    assert_eq!(r2["data"]["promise"]["state"], "resolved");
}

#[test]
fn promise_settle_after_reject_returns_existing() {
    let mut state = fresh_state();
    let promise_id = unique_id("p");

    dispatch_json(
        &mut state,
        "promise.create",
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );

    let reject = dispatch_json(
        &mut state,
        "promise.settle",
        json!({ "id": promise_id, "state": "rejected", "value": {} }),
    );
    assert_status(&reject, 200, "C-21 reject");
    assert_eq!(reject["data"]["promise"]["state"], "rejected");

    let resolve = dispatch_json(
        &mut state,
        "promise.settle",
        json!({ "id": promise_id, "state": "resolved", "value": {} }),
    );
    assert_status(&resolve, 200, "C-21 resolve after reject");
    assert_eq!(
        resolve["data"]["promise"]["state"], "rejected",
        "C-21: state must remain rejected (existing state returned)"
    );
}

#[test]
fn schedule_create_twice_returns_existing() {
    let mut state = fresh_state();
    let schedule_id = unique_id("sched");
    let body = json!({
        "id": schedule_id,
        "cron": "* * * * *",
        "promiseId": "p-{{.id}}-{{.timestamp}}",
        "promiseTimeout": 60000_i64,
        "promiseParam": {},
        "promiseTags": {},
    });

    let r1 = dispatch_json(&mut state, "schedule.create", body.clone());
    assert_status(&r1, 200, "C-23 first schedule.create");
    let created_at_1 = r1["data"]["schedule"]["createdAt"].as_i64().unwrap();

    let r2 = dispatch_json(&mut state, "schedule.create", body);
    assert_status(&r2, 200, "C-23 second schedule.create");
    let created_at_2 = r2["data"]["schedule"]["createdAt"].as_i64().unwrap();

    assert_eq!(
        created_at_1, created_at_2,
        "C-23: second create must return existing schedule with same createdAt"
    );
}

// ---- Group D: Unicode and large payloads ----

#[test]
fn unicode_promise_id() {
    let mut state = fresh_state();
    let promise_id = format!("über-promise-🚀-{}", unique_id("x"));

    let create = dispatch_json(
        &mut state,
        "promise.create",
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
    );
    assert_status(&create, 200, "D-24 create unicode id");
    assert_eq!(create["data"]["promise"]["id"], promise_id);

    let get = dispatch_json(&mut state, "promise.get", json!({ "id": promise_id }));
    assert_status(&get, 200, "D-24 get unicode id");
    assert_eq!(get["data"]["promise"]["id"], promise_id);
}

#[test]
fn unicode_origin() {
    let mut state = fresh_state();
    let origin = format!("über-origin-🌍-{}", unique_id("y"));
    let promise_id = unique_id("p");

    let create = dispatch_json_with_head(
        &mut state,
        "promise.create",
        json!({ "id": promise_id, "timeoutAt": far_future(), "param": {}, "tags": {} }),
        make_head_with_origin("c1", &origin),
    );
    assert_status(&create, 200, "D-25 unicode origin create");

    let get = dispatch_json_with_head(
        &mut state,
        "promise.get",
        json!({ "id": promise_id }),
        make_head_with_origin("c1", &origin),
    );
    assert_status(&get, 200, "D-25 unicode origin get");
}

#[test]
fn unicode_in_value_data() {
    let mut state = fresh_state();
    let promise_id = unique_id("p");
    let payload = r#"{"msg":"hello 🎉 world","val":42}"#;
    let b64 = STANDARD.encode(payload.as_bytes());

    let create = dispatch_json(
        &mut state,
        "promise.create",
        json!({
            "id": promise_id,
            "timeoutAt": far_future(),
            "param": { "data": b64 },
            "tags": {},
        }),
    );
    assert_status(&create, 200, "D-26 create with emoji data");
    assert_eq!(create["data"]["promise"]["param"]["data"], b64);

    let get = dispatch_json(&mut state, "promise.get", json!({ "id": promise_id }));
    assert_status(&get, 200, "D-26 get");
    assert_eq!(get["data"]["promise"]["param"]["data"], b64);
}

#[test]
fn large_payload_512kb() {
    let mut state = fresh_state();
    let promise_id = unique_id("p");
    let raw = vec![0xABu8; 512 * 1024];
    let b64 = STANDARD.encode(&raw);

    let resp = dispatch_json(
        &mut state,
        "promise.create",
        json!({
            "id": promise_id,
            "timeoutAt": far_future(),
            "param": { "data": b64 },
            "tags": {},
        }),
    );
    assert_status(&resp, 200, "D-27 large_payload_512kb");
}

// ---- Group E: empty object acceptance ----

#[test]
fn value_explicit_empty_object_accepted() {
    let mut state = fresh_state();
    let promise_id = unique_id("p");
    let raw = format!(
        r#"{{"id":"{promise_id}","timeoutAt":{},"param":{{}},"tags":{{}}}}"#,
        far_future()
    );
    let resp = dispatch_raw(&mut state, "promise.create", &raw, make_head("c1"));
    assert_status(&resp, 200, "E-29 value_explicit_empty_object_accepted");
    assert_eq!(resp["data"]["promise"]["id"], promise_id);
}

#[test]
fn tags_empty_object_accepted() {
    let mut state = fresh_state();
    let promise_id = unique_id("p");
    let raw = format!(
        r#"{{"id":"{promise_id}","timeoutAt":{},"param":{{}},"tags":{{}}}}"#,
        far_future()
    );
    let resp = dispatch_raw(&mut state, "promise.create", &raw, make_head("c1"));
    assert_status(&resp, 200, "E-30 tags_empty_object_accepted");
    assert_eq!(resp["data"]["promise"]["id"], promise_id);
}

// ---- Group F: NATS envelope head checks (server layer, pure) ----

#[test]
fn null_corr_id_rejected_by_nats_head_validator() {
    assert!(durable_nats::validate::validate_nats_request_head("org", "", VERSION).is_err());
}

#[test]
fn null_origin_rejected_by_nats_head_validator() {
    assert!(durable_nats::validate::validate_nats_request_head("", "c1", VERSION).is_err());
}

#[test]
fn origin_with_null_byte_rejected_by_nats_head_validator() {
    assert!(durable_nats::validate::validate_nats_request_head("bad\0org", "c1", VERSION).is_err());
}

#[test]
fn origin_too_long_rejected_by_nats_head_validator() {
    let origin = "x".repeat(durable_nats::validate::ORIGIN_MAX_LEN + 1);
    assert!(durable_nats::validate::validate_nats_request_head(&origin, "c1", VERSION).is_err());
}

#[test]
fn valid_nats_head_accepted() {
    assert!(durable_nats::validate::validate_nats_request_head("org", "c1", VERSION).is_ok());
}

#[test]
fn task_create_with_existing_pending_promise_re_acquires() {
    let mut state = fresh_state();
    let id = unique_id("tc2");
    let created = dispatch_json(
        &mut state,
        "promise.create",
        json!({
            "id": id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": {"workflow:target": "nats://w"}
        }),
    );
    assert_status(&created, 200, "C-22 setup promise.create");
    assert_eq!(state.tasks[&id].state, "pending");
    let ver = state.tasks[&id].version;

    let action = json!({
        "kind": "promise.create",
        "head": {"corrId": "a3", "version": VERSION},
        "data": {
            "id": id,
            "timeoutAt": far_future(),
            "param": {},
            "tags": {"workflow:target": "nats://w"}
        }
    });
    let second = dispatch_json(
        &mut state,
        "task.create",
        json!({ "pid": "w3", "ttl": 5000, "action": action }),
    );
    assert_status(&second, 200, "C-22 re-acquire from pending");
    assert_eq!(state.tasks[&id].state, "acquired");
    assert!(state.tasks[&id].version > ver);
}
