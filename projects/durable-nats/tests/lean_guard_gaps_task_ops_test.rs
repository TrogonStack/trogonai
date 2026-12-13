//! Offline unit tests for fence/suspend/fulfill/create Lean guard gaps.

use std::collections::HashMap;

use durable_nats::handler::{
    decode_task_create, decode_task_fence, decode_task_fulfill, decode_task_suspend, dispatch,
};
use durable_nats::promises::apply_promise_create;
use durable_nats::protocol::{
    PromiseCreateData, RawRequest, RequestHead, Tags, TaskSuspendData, Value, VERSION,
};
use durable_nats::store::{OriginState, StoredPromise, StoredTask};
use durable_nats::tasks::{handle_task_create, handle_task_fence, handle_task_suspend};
use serde_json::{json, value::RawValue, Value as JsonValue};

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

fn parse_response(bytes: &[u8]) -> JsonValue {
    serde_json::from_slice(bytes).unwrap()
}

fn target_tags(target: &str) -> HashMap<String, String> {
    let mut tags = HashMap::new();
    tags.insert("workflow:target".to_owned(), target.to_owned());
    tags
}

fn create_promise_with_target(
    state: &mut OriginState,
    id: &str,
    target: &str,
    timeout_at: i64,
    now: i64,
) {
    let data = PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(target_tags(target)),
    };
    apply_promise_create(state, &data, now, now);
}

fn insert_acquired_task(state: &mut OriginState, id: &str, pid: &str, ttl: i64, timeout_at: i64) {
    state.tasks.insert(
        id.to_owned(),
        StoredTask {
            id: id.to_owned(),
            state: "acquired".to_owned(),
            version: 1,
            resumes: Vec::new(),
            ttl: Some(ttl),
            pid: Some(pid.to_owned()),
            timeout_at: Some(timeout_at),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );
}

fn insert_settled_promise(
    state: &mut OriginState,
    id: &str,
    tags: HashMap<String, String>,
    timeout_at: i64,
) {
    state.promises.insert(
        id.to_owned(),
        StoredPromise {
            id: id.to_owned(),
            state: "resolved".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags,
            timeout_at,
            created_at: 1_000,
            settled_at: Some(timeout_at),
            settlement_seq: None,
        },
    );
}

fn make_task_create_raw(
    task_id: &str,
    target: &str,
    pid: &str,
    ttl: i64,
    timeout_at: i64,
) -> Box<RawValue> {
    let action_data = json!({
        "id": task_id,
        "timeoutAt": timeout_at,
        "param": {},
        "tags": {"workflow:target": target}
    });
    let action_req = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION},
        "data": action_data
    });
    let outer = json!({
        "pid": pid,
        "ttl": ttl,
        "action": action_req
    });
    RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap()
}

fn make_fence_raw(task_id: &str, version: i32) -> Box<RawValue> {
    let action_data = json!({
        "id": "child-promise",
        "timeoutAt": 10_000_i64,
        "param": {},
        "tags": {}
    });
    let action_req = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION},
        "data": action_data
    });
    let outer = json!({
        "id": task_id,
        "version": version,
        "action": action_req
    });
    RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap()
}

fn make_suspend_raw(task_id: &str, version: i32, actions: Vec<JsonValue>) -> Box<RawValue> {
    let outer = json!({
        "id": task_id,
        "version": version,
        "actions": actions
    });
    RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap()
}

fn make_fulfill_raw(task_id: &str, version: i32, settle_state: &str) -> Box<RawValue> {
    let action_data = json!({"id": task_id, "state": settle_state, "value": {}});
    let action_req = json!({
        "kind": "promise.settle",
        "head": {"corrId": "a", "version": VERSION},
        "data": action_data
    });
    let outer = json!({
        "id": task_id,
        "version": version,
        "action": action_req
    });
    RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap()
}

// ---- T-02 task.create ----

#[test]
fn task_create_on_settled_targeted_promise_without_task_returns_409() {
    let mut state = fresh_state();
    insert_settled_promise(
        &mut state,
        "settled-no-task",
        target_tags("nats://w"),
        10_000,
    );
    assert!(!state.tasks.contains_key("settled-no-task"));

    let head = make_head("c1");
    let raw = make_task_create_raw("settled-no-task", "nats://w", "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = handle_task_create(&mut state, &head, &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_create_on_settled_promise_with_fulfilled_task_returns_200() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-ful", target_tags("nats://w"), 10_000);
    state.tasks.insert(
        "settled-ful".to_owned(),
        StoredTask {
            id: "settled-ful".to_owned(),
            state: "fulfilled".to_owned(),
            version: 0,
            resumes: Vec::new(),
            ttl: None,
            pid: None,
            timeout_at: None,
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let head = make_head("c1");
    let raw = make_task_create_raw("settled-ful", "nats://w", "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = handle_task_create(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["settled-ful"].state, "fulfilled");
}

// ---- T-04 task.fence ----

#[test]
fn task_fence_missing_promise_returns_409() {
    let mut state = fresh_state();
    insert_acquired_task(&mut state, "fence-no-promise", "w1", 5_000, 6_000);

    let head = make_head("c1");
    let raw = make_fence_raw("fence-no-promise", 1);
    let data = decode_task_fence(&raw, &head).unwrap();
    let resp = handle_task_fence(&mut state, &head, &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_fence_not_acquired_returns_409() {
    let mut state = fresh_state();
    create_promise_with_target(&mut state, "fence-pending", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "fence-pending".to_owned(),
        StoredTask {
            id: "fence-pending".to_owned(),
            state: "pending".to_owned(),
            version: 1,
            resumes: Vec::new(),
            ttl: None,
            pid: None,
            timeout_at: Some(31_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let head = make_head("c1");
    let raw = make_fence_raw("fence-pending", 1);
    let data = decode_task_fence(&raw, &head).unwrap();
    let resp = handle_task_fence(&mut state, &head, &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_fence_version_mismatch_returns_409() {
    let mut state = fresh_state();
    create_promise_with_target(&mut state, "fence-ver", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "fence-ver".to_owned(),
        StoredTask {
            id: "fence-ver".to_owned(),
            state: "acquired".to_owned(),
            version: 2,
            resumes: Vec::new(),
            ttl: Some(5_000),
            pid: Some("w1".to_owned()),
            timeout_at: Some(6_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let head = make_head("c1");
    let raw = make_fence_raw("fence-ver", 1);
    let data = decode_task_fence(&raw, &head).unwrap();
    let resp = handle_task_fence(&mut state, &head, &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

// ---- T-06 task.suspend ----

#[test]
fn task_suspend_empty_actions_returns_400_via_dispatch_or_decode() {
    let raw = make_suspend_raw("sus-empty", 1, vec![]);
    let err = decode_task_suspend(&raw, &make_head("c1")).unwrap_err();
    assert!(
        err.to_string().contains("length") || err.to_string().contains("actions"),
        "expected empty-actions validation error, got: {err}"
    );

    let mut state = fresh_state();
    create_promise_with_target(&mut state, "sus-empty", "nats://w", 10_000, 1_000);
    insert_acquired_task(&mut state, "sus-empty", "w1", 5_000, 6_000);

    let req = RawRequest {
        kind: "task.suspend".to_owned(),
        head: make_head("c1"),
        data: raw,
    };
    let resp = dispatch(&mut state, &req, None, None, 1_000, false).unwrap();
    assert_eq!(parse_response(&resp)["head"]["status"], 400);
}

#[test]
fn task_suspend_self_await_returns_400_at_decode() {
    let action = json!({
        "kind": "promise.register_callback",
        "head": {"corrId": "a1", "version": VERSION},
        "data": {"awaiter": "sus-self", "awaited": "sus-self"}
    });
    let raw = make_suspend_raw("sus-self", 1, vec![action]);
    let err = decode_task_suspend(&raw, &make_head("c1")).unwrap_err();
    assert!(
        err.to_string().contains("differ") || err.to_string().contains("must not"),
        "expected self-await decode error, got: {err}"
    );
}

#[test]
fn task_suspend_missing_promise_returns_409() {
    let mut state = fresh_state();
    insert_acquired_task(&mut state, "sus-no-promise", "w1", 5_000, 6_000);

    let data = TaskSuspendData {
        id: "sus-no-promise".to_owned(),
        version: Some(1),
        actions: Vec::new(),
        parsed_actions: vec![durable_nats::protocol::PromiseRegisterCallbackData {
            awaiter: "sus-no-promise".to_owned(),
            awaited: "ext-p".to_owned(),
        }],
    };
    let resp = handle_task_suspend(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_suspend_not_acquired_returns_409() {
    let mut state = fresh_state();
    create_promise_with_target(&mut state, "sus-pending", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "sus-pending".to_owned(),
        StoredTask {
            id: "sus-pending".to_owned(),
            state: "pending".to_owned(),
            version: 1,
            resumes: Vec::new(),
            ttl: None,
            pid: None,
            timeout_at: Some(31_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let data = TaskSuspendData {
        id: "sus-pending".to_owned(),
        version: Some(1),
        actions: Vec::new(),
        parsed_actions: vec![durable_nats::protocol::PromiseRegisterCallbackData {
            awaiter: "sus-pending".to_owned(),
            awaited: "ext-p".to_owned(),
        }],
    };
    let resp = handle_task_suspend(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_suspend_version_mismatch_returns_409() {
    let mut state = fresh_state();
    create_promise_with_target(&mut state, "sus-ver", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "sus-ver".to_owned(),
        StoredTask {
            id: "sus-ver".to_owned(),
            state: "acquired".to_owned(),
            version: 2,
            resumes: Vec::new(),
            ttl: Some(5_000),
            pid: Some("w1".to_owned()),
            timeout_at: Some(6_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let data = TaskSuspendData {
        id: "sus-ver".to_owned(),
        version: Some(1),
        actions: Vec::new(),
        parsed_actions: vec![durable_nats::protocol::PromiseRegisterCallbackData {
            awaiter: "sus-ver".to_owned(),
            awaited: "ext-p".to_owned(),
        }],
    };
    let resp = handle_task_suspend(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

// ---- T-07 task.fulfill ----

#[test]
fn task_fulfill_invalid_settle_state_returns_400_at_decode() {
    for settle_state in ["pending", "bogus"] {
        let raw = make_fulfill_raw("ful-bad-state", 1, settle_state);
        let err = decode_task_fulfill(&raw, &make_head("c1")).unwrap_err();
        assert!(
            err.to_string().contains("promise_settle_state") || err.to_string().contains("state"),
            "expected invalid settle state error for {settle_state}, got: {err}"
        );
    }
}
