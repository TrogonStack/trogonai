//! State-machine regression cases for heartbeat pid ownership,
//! workflow:delay deferred dispatch, search kinds dispatch, task.get /
//! task.continue read-path checks, and buffered-resume dedup.
//!
//! No NATS server or Docker is required. Every test drives the pure
//! state-machine layer exactly as state_machine_gaps_test.rs does.

use std::collections::HashMap;

use durable_nats::handler::{
    decode_task_create, decode_task_fence, decode_task_fulfill, decode_task_suspend, dispatch,
};
use durable_nats::promises::{
    apply_promise_create, apply_promise_settle, apply_timeouts, handle_promise_create,
    handle_promise_register_callback, handle_promise_register_listener,
};
use durable_nats::protocol::{
    HeartbeatItem, PromiseCreateData, PromiseRegisterCallbackData, PromiseRegisterListenerData,
    PromiseSettleData, RawRequest, RequestHead, ScheduleCreateData, Tags, TaskAcquireData,
    TaskContinueData, TaskFenceData, TaskFulfillData, TaskGetData, TaskHaltData, TaskHeartbeatData,
    TaskReleaseData, TaskSuspendData, Value, TASK_RETRY_TTL, VERSION,
};
use durable_nats::schedules::handle_schedule_create;
use durable_nats::store::{OriginState, StoredPromise, StoredTask};
use durable_nats::tasks::{
    handle_task_acquire, handle_task_continue, handle_task_create, handle_task_fence,
    handle_task_fulfill, handle_task_get, handle_task_halt, handle_task_heartbeat,
    handle_task_release, handle_task_suspend,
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

fn create_data(id: &str, timeout_at: i64, tags: HashMap<String, String>) -> PromiseCreateData {
    PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(tags),
    }
}

fn target_tags(target: &str) -> HashMap<String, String> {
    let mut tags = HashMap::new();
    tags.insert("workflow:target".to_owned(), target.to_owned());
    tags
}

fn scope_tags(scope: &str) -> HashMap<String, String> {
    let mut tags = HashMap::new();
    tags.insert("workflow:scope".to_owned(), scope.to_owned());
    tags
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

fn has_execute_msg(state: &OriginState, task_id: &str) -> bool {
    let key = format!("execute:{}", task_id);
    state.messages.iter().any(|m| m.key == key)
}

/// Builds a task.create raw payload with the given action tags (used to
/// exercise targetless task.create).
fn make_task_create_raw(
    task_id: &str,
    tags: &HashMap<String, String>,
    pid: &str,
    ttl: i64,
    timeout_at: i64,
) -> Box<RawValue> {
    let action_data = json!({
        "id": task_id,
        "timeoutAt": timeout_at,
        "param": {},
        "tags": tags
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

// ---- Fix 1: task.heartbeat verifies pid ownership ----

#[test]
fn heartbeat_wrong_pid_does_not_extend_lease() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("t1", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    insert_acquired_task(&mut state, "t1", "w1", 5_000, 6_000);

    let data = TaskHeartbeatData {
        pid: "intruder".to_owned(),
        tasks: vec![HeartbeatItem {
            id: "t1".to_owned(),
            version: 1,
        }],
    };
    handle_task_heartbeat(&mut state, &make_head("c1"), &data, 10_000);
    assert_eq!(state.tasks["t1"].timeout_at, Some(6_000));
}

#[test]
fn heartbeat_owning_pid_extends_lease() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("t1", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    insert_acquired_task(&mut state, "t1", "w1", 5_000, 6_000);

    let data = TaskHeartbeatData {
        pid: "w1".to_owned(),
        tasks: vec![HeartbeatItem {
            id: "t1".to_owned(),
            version: 1,
        }],
    };
    handle_task_heartbeat(&mut state, &make_head("c1"), &data, 10_000);
    assert_eq!(state.tasks["t1"].timeout_at, Some(15_000));
}

// ---- Fix 2: workflow:delay defers the first dispatch ----

#[test]
fn delay_in_future_defers_execute_and_arms_retry_at_delay() {
    let mut state = fresh_state();
    let mut tags = target_tags("nats://w");
    tags.insert("workflow:delay".to_owned(), "50000".to_owned());
    let resp = handle_promise_create(
        &mut state,
        &make_head("c1"),
        &create_data("d1", 100_000, tags),
        1_000,
    );

    assert_eq!(parse_response(&resp)["head"]["status"], 200);
    assert!(
        !has_execute_msg(&state, "d1"),
        "delayed create must not emit execute"
    );
    assert_eq!(state.tasks["d1"].timeout_at, Some(50_000));
}

#[test]
fn delay_in_past_dispatches_immediately() {
    let mut state = fresh_state();
    let mut tags = target_tags("nats://w");
    tags.insert("workflow:delay".to_owned(), "500".to_owned());
    handle_promise_create(
        &mut state,
        &make_head("c1"),
        &create_data("d2", 100_000, tags),
        1_000,
    );

    assert!(has_execute_msg(&state, "d2"));
    assert_eq!(state.tasks["d2"].timeout_at, Some(1_000 + TASK_RETRY_TTL));
}

#[test]
fn delay_unparseable_is_ignored() {
    let mut state = fresh_state();
    let mut tags = target_tags("nats://w");
    tags.insert("workflow:delay".to_owned(), "not-a-number".to_owned());
    handle_promise_create(
        &mut state,
        &make_head("c1"),
        &create_data("d3", 100_000, tags),
        1_000,
    );

    assert!(has_execute_msg(&state, "d3"));
    assert_eq!(state.tasks["d3"].timeout_at, Some(1_000 + TASK_RETRY_TTL));
}

// ---- Fix 3: search kinds are implemented, not 501 ----

#[test]
fn search_kinds_return_200() {
    for kind in ["promise.search", "task.search", "schedule.search"] {
        let mut state = fresh_state();
        let req = RawRequest {
            kind: kind.to_owned(),
            head: make_head("c1"),
            data: serde_json::value::RawValue::from_string("{}".to_owned()).unwrap(),
        };
        let resp = dispatch(&mut state, &req, None, None, 1_000, false).unwrap();
        assert_eq!(parse_response(&resp)["head"]["status"], 200, "kind {kind}");
    }
}

// ---- Fix 4: task.get / task.continue read-path checks ----

#[test]
fn task_get_missing_promise_returns_404() {
    let mut state = fresh_state();
    insert_acquired_task(&mut state, "orphan", "w1", 5_000, 6_000);

    let resp = handle_task_get(
        &state,
        &make_head("c1"),
        &TaskGetData {
            id: "orphan".to_owned(),
        },
        1_000,
    );
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

#[test]
fn task_get_projects_fulfilled_when_promise_settled() {
    let mut state = fresh_state();
    state.promises.insert(
        "p1".to_owned(),
        StoredPromise {
            id: "p1".to_owned(),
            state: "resolved".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags: target_tags("nats://w"),
            timeout_at: 100_000,
            created_at: 1_000,
            settled_at: Some(2_000),
            settlement_seq: None,
        },
    );
    insert_acquired_task(&mut state, "p1", "w1", 5_000, 6_000);

    let resp = handle_task_get(
        &state,
        &make_head("c1"),
        &TaskGetData {
            id: "p1".to_owned(),
        },
        3_000,
    );
    let body = parse_response(&resp);
    assert_eq!(body["head"]["status"], 200);
    assert_eq!(body["data"]["task"]["state"], "fulfilled");
    assert_eq!(body["data"]["task"]["version"], 1);
    assert_eq!(body["data"]["task"]["resumes"], serde_json::json!([]));
    assert!(body["data"]["task"].get("ttl").is_none());
    assert!(body["data"]["task"].get("pid").is_none());
}

#[test]
fn task_get_returns_live_task_while_promise_pending() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("p2", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    insert_acquired_task(&mut state, "p2", "w1", 5_000, 6_000);

    let resp = handle_task_get(
        &state,
        &make_head("c1"),
        &TaskGetData {
            id: "p2".to_owned(),
        },
        2_000,
    );
    let body = parse_response(&resp);
    assert_eq!(body["data"]["task"]["state"], "acquired");
    assert_eq!(body["data"]["task"]["pid"], "w1");
}

#[test]
fn task_continue_missing_promise_returns_404() {
    let mut state = fresh_state();
    state.tasks.insert(
        "h1".to_owned(),
        StoredTask {
            id: "h1".to_owned(),
            state: "halted".to_owned(),
            version: 1,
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

    let resp = handle_task_continue(
        &mut state,
        &make_head("c1"),
        &TaskContinueData {
            id: "h1".to_owned(),
        },
        1_000,
    );
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
    assert_eq!(state.tasks["h1"].state, "halted");
}

// ---- Fix 5: buffered-resume dedup and fulfilled-task skip ----

#[test]
fn register_callback_on_settled_awaited_dedups_buffered_resumes() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("aw", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    insert_acquired_task(&mut state, "aw", "w1", 5_000, 6_000);
    // Tagged with a target so it is external and eligible for register_callback.
    state.promises.insert(
        "p".to_owned(),
        StoredPromise {
            id: "p".to_owned(),
            state: "resolved".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags: target_tags("nats://other-worker"),
            timeout_at: 100_000,
            created_at: 1_000,
            settled_at: Some(2_000),
            settlement_seq: None,
        },
    );

    let data = PromiseRegisterCallbackData {
        awaiter: "aw".to_owned(),
        awaited: "p".to_owned(),
    };
    handle_promise_register_callback(&mut state, &make_head("c1"), &data, 3_000);
    handle_promise_register_callback(&mut state, &make_head("c2"), &data, 3_000);

    assert_eq!(state.tasks["aw"].resumes, vec!["p".to_owned()]);
    assert_eq!(state.tasks["aw"].state, "acquired");
}

#[test]
fn resume_skips_fulfilled_awaiter_task() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("aw", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    state.tasks.insert(
        "aw".to_owned(),
        StoredTask {
            id: "aw".to_owned(),
            state: "fulfilled".to_owned(),
            version: 2,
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
    // Tagged with a target so it is external and eligible for register_callback.
    state.promises.insert(
        "p".to_owned(),
        StoredPromise {
            id: "p".to_owned(),
            state: "resolved".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags: target_tags("nats://other-worker"),
            timeout_at: 100_000,
            created_at: 1_000,
            settled_at: Some(2_000),
            settlement_seq: None,
        },
    );

    let data = PromiseRegisterCallbackData {
        awaiter: "aw".to_owned(),
        awaited: "p".to_owned(),
    };
    handle_promise_register_callback(&mut state, &make_head("c1"), &data, 3_000);

    assert!(state.tasks["aw"].resumes.is_empty());
    assert_eq!(state.tasks["aw"].state, "fulfilled");
}

#[test]
fn settle_wakes_suspended_awaiter_replacing_resumes() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("aw", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    {
        let task = state.tasks.get_mut("aw").unwrap();
        task.state = "suspended".to_owned();
        task.resumes = vec!["stale".to_owned()];
        task.timeout_at = None;
    }
    apply_promise_create(
        &mut state,
        &create_data("p", 100_000, HashMap::new()),
        1_000,
        1_000,
    );
    state
        .callbacks
        .insert("p".to_owned(), vec!["aw".to_owned()]);

    let settle = PromiseSettleData {
        id: "p".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let (status, _) = apply_promise_settle(&mut state, &settle, 2_000);
    assert_eq!(status, 200);

    let task = &state.tasks["aw"];
    assert_eq!(task.state, "pending");
    assert_eq!(task.resumes, vec!["p".to_owned()]);
    assert_eq!(task.timeout_at, Some(2_000 + TASK_RETRY_TTL));
    assert!(has_execute_msg(&state, "aw"));
}

// ---- Fix 6: task.create requires a non-empty workflow:target tag on the
// nested action (upstream spec re-added this requirement; targetless
// task.create now 400s instead of succeeding) ----

#[test]
fn targetless_task_create_fresh_returns_400_and_creates_nothing() {
    let mut state = fresh_state();
    let head = make_head("c1");
    let raw = make_task_create_raw("tl1", &HashMap::new(), "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 400);
    assert!(!state.tasks.contains_key("tl1"));
    assert!(!state.promises.contains_key("tl1"));
}

#[test]
fn targetless_task_create_with_empty_target_tag_returns_400() {
    let mut state = fresh_state();
    let head = make_head("c1");
    let mut tags = HashMap::new();
    tags.insert("workflow:target".to_owned(), String::new());
    let raw = make_task_create_raw("tl2", &tags, "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 400);
    assert!(!state.tasks.contains_key("tl2"));
    assert!(!state.promises.contains_key("tl2"));
}

#[test]
fn task_create_on_existing_targetless_promise_with_targetless_action_returns_400() {
    let mut state = fresh_state();
    state.promises.insert(
        "tl3".to_owned(),
        StoredPromise {
            id: "tl3".to_owned(),
            state: "pending".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags: HashMap::new(),
            timeout_at: 30_000,
            created_at: 1_000,
            settled_at: None,
            settlement_seq: None,
        },
    );

    let head = make_head("c1");
    let raw = make_task_create_raw("tl3", &HashMap::new(), "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    // The action's own workflow:target tag is checked before the existing
    // promise's target check, so a targetless action now 400s even though
    // the pre-existing promise is also targetless.
    assert_eq!(parse_response(&resp)["head"]["status"], 400);
}

#[test]
fn task_create_on_existing_targeted_promise_without_task_returns_409() {
    let mut state = fresh_state();
    state.promises.insert(
        "tl4".to_owned(),
        StoredPromise {
            id: "tl4".to_owned(),
            state: "pending".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags: target_tags("nats://w"),
            timeout_at: 30_000,
            created_at: 1_000,
            settled_at: None,
            settlement_seq: None,
        },
    );
    assert!(!state.tasks.contains_key("tl4"));

    let head = make_head("c1");
    let raw = make_task_create_raw("tl4", &target_tags("nats://w"), "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

// ---- Fix 7: task.acquire on a task with a missing promise doesn't panic, returns 409 ----

#[test]
fn task_acquire_missing_promise_returns_409_without_panic() {
    let mut state = fresh_state();
    insert_acquired_task(&mut state, "orphan-acq", "w1", 5_000, 6_000);
    state.tasks.get_mut("orphan-acq").unwrap().state = "pending".to_owned();
    state.tasks.get_mut("orphan-acq").unwrap().version = 0;

    let data = TaskAcquireData {
        id: "orphan-acq".to_owned(),
        version: Some(0),
        pid: "w2".to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let resp = handle_task_acquire(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

// ---- Fix 8: task.acquire/release/suspend/fence/fulfill on a task whose promise
// has settled all return 409 ----

#[test]
fn task_acquire_on_settled_promise_returns_409() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-acq", target_tags("nats://w"), 10_000);
    state.tasks.insert(
        "settled-acq".to_owned(),
        StoredTask {
            id: "settled-acq".to_owned(),
            state: "pending".to_owned(),
            version: 0,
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

    let data = TaskAcquireData {
        id: "settled-acq".to_owned(),
        version: Some(0),
        pid: "w1".to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let resp = handle_task_acquire(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_release_on_settled_promise_returns_409() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-rel", target_tags("nats://w"), 10_000);
    insert_acquired_task(&mut state, "settled-rel", "w1", 5_000, 6_000);

    let data = TaskReleaseData {
        id: "settled-rel".to_owned(),
        version: Some(1),
        retry: None,
    };
    let resp = handle_task_release(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_suspend_on_settled_promise_returns_409() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-sus", target_tags("nats://w"), 10_000);
    insert_acquired_task(&mut state, "settled-sus", "w1", 5_000, 6_000);

    let data = TaskSuspendData {
        id: "settled-sus".to_owned(),
        version: Some(1),
        actions: Vec::new(),
        parsed_actions: Vec::new(),
    };
    let resp = handle_task_suspend(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_fence_on_settled_promise_returns_409() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-fen", target_tags("nats://w"), 10_000);
    insert_acquired_task(&mut state, "settled-fen", "w1", 5_000, 6_000);

    let action_req = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION},
        "data": {"id": "child", "timeoutAt": 20_000, "param": {}, "tags": {}}
    });
    let outer = json!({
        "id": "settled-fen",
        "version": 1,
        "action": action_req
    });
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    let data: TaskFenceData =
        durable_nats::handler::decode_task_fence(&raw, &make_head("c1")).unwrap();
    let resp = handle_task_fence(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

#[test]
fn task_fulfill_on_settled_promise_returns_409() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-ful", target_tags("nats://w"), 10_000);
    insert_acquired_task(&mut state, "settled-ful", "w1", 5_000, 6_000);

    let action_data = json!({"id": "settled-ful", "state": "resolved", "value": {}});
    let action_req = json!({
        "kind": "promise.settle",
        "head": {"corrId": "a", "version": VERSION},
        "data": action_data
    });
    let outer = json!({
        "id": "settled-ful",
        "version": 1,
        "action": action_req
    });
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    let data: TaskFulfillData = decode_task_fulfill(&raw, &make_head("c1")).unwrap();
    let resp = handle_task_fulfill(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

// ---- Fix 9: task.fulfill on a task whose promise is missing returns 409 ----

#[test]
fn task_fulfill_on_missing_promise_returns_409() {
    let mut state = fresh_state();
    insert_acquired_task(&mut state, "no-promise-ful", "w1", 5_000, 6_000);

    let action_data = json!({"id": "no-promise-ful", "state": "resolved", "value": {}});
    let action_req = json!({
        "kind": "promise.settle",
        "head": {"corrId": "a", "version": VERSION},
        "data": action_data
    });
    let outer = json!({
        "id": "no-promise-ful",
        "version": 1,
        "action": action_req
    });
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    let data: TaskFulfillData = decode_task_fulfill(&raw, &make_head("c1")).unwrap();
    let resp = handle_task_fulfill(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

// ---- Fix 10: heartbeat skips items whose promise is settled ----

#[test]
fn heartbeat_skips_item_whose_promise_is_settled() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-hb", target_tags("nats://w"), 10_000);
    insert_acquired_task(&mut state, "settled-hb", "w1", 5_000, 6_000);

    let data = TaskHeartbeatData {
        pid: "w1".to_owned(),
        tasks: vec![HeartbeatItem {
            id: "settled-hb".to_owned(),
            version: 1,
        }],
    };
    handle_task_heartbeat(&mut state, &make_head("c1"), &data, 10_000);
    assert_eq!(
        state.tasks["settled-hb"].timeout_at,
        Some(6_000),
        "timeout_at must not change"
    );
}

// ---- Fix 11: settle_promise fulfills same-id tasks and scrubs callbacks
// unconditionally, even without a workflow:target tag ----

#[test]
fn settle_promise_fulfills_same_id_task_without_target() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("notarget1", 100_000, HashMap::new()),
        1_000,
        1_000,
    );
    insert_acquired_task(&mut state, "notarget1", "w1", 5_000, 6_000);

    let settle = PromiseSettleData {
        id: "notarget1".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let (status, _) = apply_promise_settle(&mut state, &settle, 2_000);
    assert_eq!(status, 200);
    assert_eq!(state.tasks["notarget1"].state, "fulfilled");
    assert!(state.tasks["notarget1"].timeout_at.is_none());
}

#[test]
fn settle_promise_scrubs_callback_awaiter_lists_even_without_a_task() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("nodep-target", 100_000, HashMap::new()),
        1_000,
        1_000,
    );
    // "nodep-target" has registered itself as an awaiter of "dep" but has no task of its own.
    state
        .callbacks
        .insert("dep".to_owned(), vec!["nodep-target".to_owned()]);
    apply_promise_create(
        &mut state,
        &create_data("nodep-target", 100_000, HashMap::new()),
        1_000,
        1_000,
    );

    let settle = PromiseSettleData {
        id: "nodep-target".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let (status, _) = apply_promise_settle(&mut state, &settle, 2_000);
    assert_eq!(status, 200);
    assert!(
        !state
            .callbacks
            .get("dep")
            .map(|v| v.contains(&"nodep-target".to_owned()))
            .unwrap_or(false),
        "settled promise must be scrubbed from callback awaiter lists even without a task"
    );
}

// ---- Fix 12: retry TTL is configurable per server instance ----

#[test]
fn origin_state_defaults_retry_ttl_to_constant() {
    assert_eq!(fresh_state().retry_ttl, TASK_RETRY_TTL);
}

#[test]
fn custom_retry_ttl_arms_release_retry_timeout() {
    let mut state = fresh_state();
    state.retry_ttl = 7_000;
    apply_promise_create(
        &mut state,
        &create_data("rt1", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    insert_acquired_task(&mut state, "rt1", "w1", 5_000, 6_000);

    let data = TaskReleaseData {
        id: "rt1".to_owned(),
        version: Some(1),
        retry: None,
    };
    let resp = handle_task_release(&mut state, &make_head("c1"), &data, 10_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);
    assert_eq!(state.tasks["rt1"].timeout_at, Some(10_000 + 7_000));
}

#[test]
fn custom_retry_ttl_arms_suspended_awaiter_wake() {
    let mut state = fresh_state();
    state.retry_ttl = 7_000;
    apply_promise_create(
        &mut state,
        &create_data("aw-rt", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    {
        let task = state.tasks.get_mut("aw-rt").unwrap();
        task.state = "suspended".to_owned();
        task.timeout_at = None;
    }
    apply_promise_create(
        &mut state,
        &create_data("p-rt", 100_000, HashMap::new()),
        1_000,
        1_000,
    );
    state
        .callbacks
        .insert("p-rt".to_owned(), vec!["aw-rt".to_owned()]);

    let settle = PromiseSettleData {
        id: "p-rt".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let (status, _) = apply_promise_settle(&mut state, &settle, 2_000);
    assert_eq!(status, 200);
    assert_eq!(state.tasks["aw-rt"].state, "pending");
    assert_eq!(state.tasks["aw-rt"].timeout_at, Some(2_000 + 7_000));
}

// ---- Fix 13: timeout-sweep settlement is backdated, resume arming is not ----

#[test]
fn timeout_sweep_backdates_settlement_but_arms_resume_from_real_now() {
    let mut state = fresh_state();
    state.retry_ttl = 5_000;
    apply_promise_create(
        &mut state,
        &create_data("aw-sw", 500_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    {
        let task = state.tasks.get_mut("aw-sw").unwrap();
        task.state = "suspended".to_owned();
        task.timeout_at = None;
    }
    apply_promise_create(
        &mut state,
        &create_data("p-sw", 10_000, HashMap::new()),
        1_000,
        1_000,
    );
    state
        .callbacks
        .insert("p-sw".to_owned(), vec!["aw-sw".to_owned()]);

    // The sweep runs long after the promise expired.
    apply_timeouts(&mut state, 100_000);

    assert_eq!(state.promises["p-sw"].state, "rejected_timedout");
    assert_eq!(
        state.promises["p-sw"].settled_at,
        Some(10_000),
        "settlement must be backdated to the expiry instant"
    );
    let task = &state.tasks["aw-sw"];
    assert_eq!(task.state, "pending");
    assert_eq!(
        task.timeout_at,
        Some(100_000 + 5_000),
        "the woken awaiter's retry deadline must be armed from the real clock, not the expiry instant"
    );
}

// ---- Fix 14: settlement enqueues unblock before resume, per the spec ----

#[test]
fn settlement_enqueues_unblock_before_execute() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("aw-ord", 500_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    {
        let task = state.tasks.get_mut("aw-ord").unwrap();
        task.state = "suspended".to_owned();
        task.timeout_at = None;
    }
    apply_promise_create(
        &mut state,
        &create_data("p-ord", 500_000, HashMap::new()),
        1_000,
        1_000,
    );
    state
        .callbacks
        .insert("p-ord".to_owned(), vec!["aw-ord".to_owned()]);
    state
        .listeners
        .insert("p-ord".to_owned(), vec!["nats://listener".to_owned()]);
    state.messages.clear();

    let settle = PromiseSettleData {
        id: "p-ord".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    apply_promise_settle(&mut state, &settle, 2_000);

    let unblock_idx = state
        .messages
        .iter()
        .position(|m| m.key.starts_with("unblock:"));
    let execute_idx = state
        .messages
        .iter()
        .position(|m| m.key.starts_with("execute:"));
    assert!(unblock_idx.is_some() && execute_idx.is_some());
    assert!(
        unblock_idx < execute_idx,
        "unblock must be enqueued before the awaiter's execute"
    );
}

// ---- Fix 15: promise.register_callback requires the awaited promise to be
// external (target, timer, or workflow:external=true); upstream spec re-added
// this requirement so a plain/internal awaited promise now 422s ----

#[test]
fn register_callback_on_non_external_awaited_returns_422() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("aw-int", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    apply_promise_create(
        &mut state,
        &create_data("p-int", 100_000, HashMap::new()),
        1_000,
        1_000,
    );

    let data = PromiseRegisterCallbackData {
        awaiter: "aw-int".to_owned(),
        awaited: "p-int".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &make_head("c1"), &data, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 422);
    assert_eq!(v["data"], "awaited promise is not external");
    assert!(state
        .callbacks
        .get("p-int")
        .is_none_or(|awaiters| awaiters.is_empty()));
}

// ---- Fix 16: promise.register_listener requires the awaited promise to be
// external (target, timer, or workflow:external=true); upstream spec re-added
// this requirement so a plain/internal awaited promise now 422s ----

#[test]
fn register_listener_on_non_external_awaited_returns_422() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("p-int-l", 100_000, HashMap::new()),
        1_000,
        1_000,
    );

    let data = PromiseRegisterListenerData {
        awaited: "p-int-l".to_owned(),
        address: "nats://listener".to_owned(),
    };
    let resp = handle_promise_register_listener(&mut state, &make_head("c1"), &data, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 422);
    assert_eq!(v["data"], "awaited promise is not external");
    assert!(state.listeners.get("p-int-l").is_none_or(|l| l.is_empty()));
}

// ---- Fix 17: task.halt requires a backing promise; a missing promise 404s
// and a settled (or expired) promise 409s, mirroring the other task handlers'
// backing-promise guards ----

#[test]
fn task_halt_missing_promise_returns_404() {
    let mut state = fresh_state();
    insert_acquired_task(&mut state, "no-promise-halt", "w1", 5_000, 6_000);

    let data = TaskHaltData {
        id: "no-promise-halt".to_owned(),
    };
    let resp = handle_task_halt(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 404);
}

#[test]
fn task_halt_on_settled_promise_returns_409() {
    let mut state = fresh_state();
    insert_settled_promise(&mut state, "settled-halt", target_tags("nats://w"), 10_000);
    insert_acquired_task(&mut state, "settled-halt", "w1", 5_000, 6_000);

    let data = TaskHaltData {
        id: "settled-halt".to_owned(),
    };
    let resp = handle_task_halt(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 409);
}

// ---- Fix 18: task.suspend requires every awaited promise to be external
// (target, timer, or workflow:external=true), the same guard as
// register_callback / register_listener; a plain/internal awaited 422s and
// nothing is registered ----

#[test]
fn task_suspend_on_non_external_awaited_returns_422() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("sus-t", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    insert_acquired_task(&mut state, "sus-t", "w1", 5_000, 6_000);
    apply_promise_create(
        &mut state,
        &create_data("p-int-s", 100_000, HashMap::new()),
        1_000,
        1_000,
    );

    let data = TaskSuspendData {
        id: "sus-t".to_owned(),
        version: Some(1),
        actions: Vec::new(),
        parsed_actions: vec![PromiseRegisterCallbackData {
            awaiter: "sus-t".to_owned(),
            awaited: "p-int-s".to_owned(),
        }],
    };
    let resp = handle_task_suspend(&mut state, &make_head("c1"), &data, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 422);
    assert_eq!(v["data"], "awaited promise is not external");
    assert!(state
        .callbacks
        .get("p-int-s")
        .is_none_or(|awaiters| awaiters.is_empty()));
    assert_eq!(state.tasks["sus-t"].state, "acquired");
}

#[test]
fn malformed_workflow_delay_dispatches_immediately() {
    let mut state = fresh_state();
    let mut tags = target_tags("nats://w");
    tags.insert("workflow:delay".to_owned(), "not-a-number".to_owned());
    let head = make_head("c1");
    let data = create_data("p-bad-delay", 100_000, tags);
    let resp = handle_promise_create(&mut state, &head, &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);
    assert!(
        has_execute_msg(&state, "p-bad-delay"),
        "a malformed workflow:delay must not defer the first dispatch"
    );
    assert_eq!(
        state.tasks["p-bad-delay"].timeout_at,
        Some(1_000 + TASK_RETRY_TTL),
        "the retry timeout must be armed at now + retry_ttl, not at a garbage delay instant"
    );
}

// ---- Fix 19: task.suspend rejects a duplicated awaited list at decode
// (400), matching the spec's eraseDups guard ----

#[test]
fn task_suspend_duplicate_awaited_rejected_at_decode() {
    let action = |corr: &str| {
        json!({
            "kind": "promise.register_callback",
            "head": {"corrId": corr, "version": VERSION},
            "data": {"awaiter": "sus-dup", "awaited": "p-ext-dup"}
        })
    };
    let outer = json!({
        "id": "sus-dup",
        "version": 1,
        "actions": [action("a1"), action("a2")]
    });
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    let err = decode_task_suspend(&raw, &make_head("c1")).unwrap_err();
    assert!(
        err.to_string().contains("distinct"),
        "expected duplicate-awaited decode error, got: {err}"
    );
}

// ---- Fix: a timer is never targeted (leading guard before any state lookup) ----

#[test]
fn promise_create_timer_targeted_returns_400() {
    let mut state = fresh_state();
    let mut tags = target_tags("nats://w");
    tags.insert("workflow:timer".to_owned(), "true".to_owned());
    let data = create_data("p-timer-tgt", 10_000, tags);
    let resp = handle_promise_create(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 400);
    assert!(!state.promises.contains_key("p-timer-tgt"));
}

#[test]
fn task_create_timer_targeted_returns_400() {
    let mut state = fresh_state();
    let mut tags = target_tags("nats://w");
    tags.insert("workflow:timer".to_owned(), "true".to_owned());
    let raw = make_task_create_raw("tc-timer-tgt", &tags, "pid1", 5_000, 10_000);
    let data = decode_task_create(&raw, &make_head("c1")).unwrap();
    let resp = handle_task_create(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 400);
    assert!(!state.promises.contains_key("tc-timer-tgt"));
    assert!(!state.tasks.contains_key("tc-timer-tgt"));
}

#[test]
fn schedule_create_timer_targeted_promise_tags_returns_400() {
    let mut state = fresh_state();
    let mut tags = target_tags("nats://w");
    tags.insert("workflow:timer".to_owned(), "true".to_owned());
    let data = ScheduleCreateData {
        id: "sched-timer-tgt".to_owned(),
        cron: "* * * * *".to_owned(),
        promise_id: "p-{{.id}}".to_owned(),
        promise_timeout: Some(60_000),
        promise_param: Value::default(),
        promise_tags: Tags(tags),
    };
    let resp = handle_schedule_create(&mut state, &make_head("c1"), &data, 0);
    assert_eq!(parse_response(&resp)["head"]["status"], 400);
    assert!(!state.schedules.contains_key("sched-timer-tgt"));
}

#[test]
fn task_fence_promise_create_action_timer_targeted_returns_400() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("tf-timer-tgt", 10_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    insert_acquired_task(&mut state, "tf-timer-tgt", "w1", 5_000, 6_000);

    let action_req = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION},
        "data": {
            "id": "child-timer-tgt",
            "timeoutAt": 20_000,
            "param": {},
            "tags": {"workflow:timer": "true", "workflow:target": "nats://w"}
        }
    });
    let outer = json!({
        "id": "tf-timer-tgt",
        "version": 1,
        "action": action_req
    });
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    let data: TaskFenceData = decode_task_fence(&raw, &make_head("c1")).unwrap();
    let resp = handle_task_fence(&mut state, &make_head("c1"), &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["data"]["action"]["head"]["status"], 400);
    assert!(!state.promises.contains_key("child-timer-tgt"));
}

#[test]
fn timer_with_empty_target_is_accepted() {
    // An empty-string workflow:target counts as no target, so a timer
    // tagged with an empty target is not timer-targeted and is accepted.
    let mut state = fresh_state();
    let mut tags = HashMap::new();
    tags.insert("workflow:timer".to_owned(), "true".to_owned());
    tags.insert("workflow:target".to_owned(), String::new());
    let data = create_data("p-timer-empty-tgt", 10_000, tags);
    let resp = handle_promise_create(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);
    assert!(state.promises.contains_key("p-timer-empty-tgt"));
}

// ---- Fix: workflow:scope == "global" makes a promise externally awaitable ----

#[test]
fn register_callback_on_scope_global_awaited_returns_200() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("awaited-scope", 10_000, scope_tags("global")),
        1_000,
        1_000,
    );
    apply_promise_create(
        &mut state,
        &create_data("awaiter-scope", 10_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    let data = PromiseRegisterCallbackData {
        awaiter: "awaiter-scope".to_owned(),
        awaited: "awaited-scope".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);
}

#[test]
fn register_callback_on_scope_other_awaited_returns_422() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("awaited-scope-o", 10_000, scope_tags("other")),
        1_000,
        1_000,
    );
    apply_promise_create(
        &mut state,
        &create_data("awaiter-scope-o", 10_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    let data = PromiseRegisterCallbackData {
        awaiter: "awaiter-scope-o".to_owned(),
        awaited: "awaited-scope-o".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 422);
}

#[test]
fn register_listener_on_scope_global_awaited_returns_200() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("p-scope-l", 10_000, scope_tags("global")),
        1_000,
        1_000,
    );
    let data = PromiseRegisterListenerData {
        awaited: "p-scope-l".to_owned(),
        address: "nats://listener".to_owned(),
    };
    let resp = handle_promise_register_listener(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);
}

#[test]
fn register_listener_on_scope_other_awaited_returns_422() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("p-scope-l-o", 10_000, scope_tags("other")),
        1_000,
        1_000,
    );
    let data = PromiseRegisterListenerData {
        awaited: "p-scope-l-o".to_owned(),
        address: "nats://listener".to_owned(),
    };
    let resp = handle_promise_register_listener(&mut state, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 422);
}
