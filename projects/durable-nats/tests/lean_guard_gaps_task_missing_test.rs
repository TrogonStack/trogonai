//! Offline unit tests for missing-task 404 responses and continue/release/halt gaps.

use std::collections::HashMap;

use durable_nats::handler::{decode_task_fence, decode_task_fulfill};
use durable_nats::promises::apply_promise_create;
use durable_nats::protocol::{
    PromiseCreateData, RequestHead, Tags, TaskAcquireData, TaskContinueData, TaskFulfillData,
    TaskHaltData, TaskReleaseData, TaskSuspendData, Value, VERSION,
};
use durable_nats::store::{OriginState, StoredPromise, StoredTask};
use durable_nats::tasks::{
    handle_task_acquire, handle_task_continue, handle_task_fence, handle_task_fulfill,
    handle_task_halt, handle_task_release, handle_task_suspend,
};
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

fn make_suspend_data(task_id: &str, version: i32) -> TaskSuspendData {
    TaskSuspendData {
        id: task_id.to_owned(),
        version: Some(version),
        actions: Vec::new(),
        parsed_actions: Vec::new(),
    }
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

fn make_fulfill_data(task_id: &str, version: i32) -> TaskFulfillData {
    let action_data = json!({"id": task_id, "state": "resolved", "value": {}});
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
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    decode_task_fulfill(&raw, &make_head("c")).unwrap()
}

// ---- Missing task → 404 ----

#[test]
fn task_acquire_missing_task_returns_404() {
    let mut state = fresh_state();
    let data = TaskAcquireData {
        id: "no-such-task".to_owned(),
        version: Some(0),
        pid: "p1".to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let resp = handle_task_acquire(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

#[test]
fn task_release_missing_task_returns_404() {
    let mut state = fresh_state();
    let data = TaskReleaseData {
        id: "no-such-task".to_owned(),
        version: Some(1),
        retry: None,
    };
    let resp = handle_task_release(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

#[test]
fn task_suspend_missing_task_returns_404() {
    let mut state = fresh_state();
    let data = make_suspend_data("no-such-task", 1);
    let resp = handle_task_suspend(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

#[test]
fn task_fence_missing_task_returns_404() {
    let mut state = fresh_state();
    let head = make_head("c1");
    let raw = make_fence_raw("no-such-task", 1);
    let data = decode_task_fence(&raw, &head).unwrap();
    let resp = handle_task_fence(&mut state, &head, &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

#[test]
fn task_fulfill_missing_task_returns_404() {
    let mut state = fresh_state();
    let data = make_fulfill_data("no-such-task", 1);
    let resp = handle_task_fulfill(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

#[test]
fn task_halt_missing_task_returns_404() {
    let mut state = fresh_state();
    let data = TaskHaltData {
        id: "no-such-task".to_owned(),
    };
    let resp = handle_task_halt(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

#[test]
fn task_continue_missing_task_returns_404() {
    let mut state = fresh_state();
    let data = TaskContinueData {
        id: "no-such-task".to_owned(),
    };
    let resp = handle_task_continue(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

// ---- Other gaps ----

#[test]
fn task_release_missing_promise_returns_409() {
    let mut state = fresh_state();
    insert_acquired_task(&mut state, "release-no-promise", "w1", 5_000, 6_000);

    let data = TaskReleaseData {
        id: "release-no-promise".to_owned(),
        version: Some(1),
        retry: None,
    };
    let resp = handle_task_release(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_release_version_mismatch_returns_409() {
    let mut state = fresh_state();
    create_promise_with_target(&mut state, "release-ver", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "release-ver".to_owned(),
        StoredTask {
            id: "release-ver".to_owned(),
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

    let data = TaskReleaseData {
        id: "release-ver".to_owned(),
        version: Some(1),
        retry: None,
    };
    let resp = handle_task_release(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_continue_on_settled_promise_returns_409() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-cont", target_tags("nats://w"), 10_000);
    state.tasks.insert(
        "settled-cont".to_owned(),
        StoredTask {
            id: "settled-cont".to_owned(),
            state: "halted".to_owned(),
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

    let data = TaskContinueData {
        id: "settled-cont".to_owned(),
    };
    let resp = handle_task_continue(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
    assert_eq!(state.tasks["settled-cont"].state, "halted");
}

#[test]
fn task_fulfill_not_acquired_returns_409() {
    let mut state = fresh_state();
    create_promise_with_target(&mut state, "fulfill-pending", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "fulfill-pending".to_owned(),
        StoredTask {
            id: "fulfill-pending".to_owned(),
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

    let data = make_fulfill_data("fulfill-pending", 1);
    let resp = handle_task_fulfill(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}
