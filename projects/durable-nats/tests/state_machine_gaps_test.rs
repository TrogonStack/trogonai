//! Unit tests closing coverage gaps identified by the production-readiness audit.
//!
//! No NATS server or Docker is required. Every test drives the pure state-machine
//! layer exactly as task_state_machine_test.rs and production_readiness_test.rs do.

use durable_nats::cron::{nats_cron, parse_cron};
use durable_nats::promises::{apply_promise_create, apply_promise_settle, settle_promise};
use durable_nats::protocol::{
    HeartbeatItem, PromiseCreateData, PromiseSettleData, RequestHead, Tags, TaskContinueData,
    TaskHaltData, TaskHeartbeatData, TaskTimeoutData, Value, TASK_TIMEOUT_TYPE_LEASE, VERSION,
};
use durable_nats::store::{OriginState, StoredPromise, StoredTask};
use durable_nats::tasks::{
    handle_task_continue, handle_task_halt, handle_task_heartbeat, handle_task_timeout,
};
use serde_json::Value as JsonValue;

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

fn create_promise_with_target(
    state: &mut OriginState,
    id: &str,
    target: &str,
    timeout_at: i64,
    now: i64,
) {
    let mut tags = std::collections::HashMap::new();
    tags.insert("workflow:target".to_owned(), target.to_owned());
    let data = PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(tags),
    };
    apply_promise_create(state, &data, now, now);
}

// ---- Gap 1: stale TASK_TIMEOUT_TYPE_LEASE after task.release ----

#[test]
fn task_timeout_lease_on_pending_task_is_noop_stale_timeout_at() {
    // After task.release, the task is pending. A TASK_TIMEOUT_TYPE_LEASE
    // timeout that was scheduled before the release (with a different
    // timeout_at than the current one) must be a no-op: the task stays
    // pending and timeout_at is unchanged.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "gap1", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "gap1".to_owned(),
        StoredTask {
            id: "gap1".to_owned(),
            state: "pending".to_owned(),
            version: 2,
            resumes: vec![],
            ttl: None,
            pid: None,
            timeout_at: Some(9_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    // A TASK_TIMEOUT_TYPE_LEASE with the old timeout_at (7_000) must be a no-op
    // because the current task.state is "pending" (not "acquired").
    let data = TaskTimeoutData {
        id: "gap1".to_owned(),
        version: 2,
        timeout_type: TASK_TIMEOUT_TYPE_LEASE,
        timeout_at: 7_000,
    };
    let result = handle_task_timeout(&mut state, &head, &data, 7_000);
    assert!(result.is_none());
    assert_eq!(
        state.tasks["gap1"].state, "pending",
        "state must remain pending"
    );
    assert_eq!(
        state.tasks["gap1"].timeout_at,
        Some(9_000),
        "timeout_at must be unchanged"
    );
}

// ---- Gap 2: task.halt on an acquired task ----

#[test]
fn task_halt_acquired_transitions_to_halted_with_lease_cleared_and_purge_timeout() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "gap2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "gap2".to_owned(),
        StoredTask {
            id: "gap2".to_owned(),
            state: "acquired".to_owned(),
            version: 3,
            resumes: vec![],
            ttl: Some(5_000),
            pid: Some("worker-1".to_owned()),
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

    let data = TaskHaltData {
        id: "gap2".to_owned(),
    };
    let resp = handle_task_halt(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["gap2"].state, "halted");
    assert!(
        state.tasks["gap2"].ttl.is_none(),
        "ttl must be cleared on halt"
    );
    assert!(
        state.tasks["gap2"].pid.is_none(),
        "pid must be cleared on halt"
    );
    assert!(
        state.tasks["gap2"].timeout_at.is_none(),
        "timeout_at must be cleared on halt"
    );
    assert!(
        state
            .timeouts
            .iter()
            .any(|t| t.op == "purge" && t.subject.contains("task")),
        "halt must enqueue a purge timeout for the lease"
    );
}

// ---- Gap 3: task.continue leaves version unchanged ----

#[test]
fn task_continue_does_not_increment_version() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "gap3", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "gap3".to_owned(),
        StoredTask {
            id: "gap3".to_owned(),
            state: "halted".to_owned(),
            version: 7,
            resumes: vec![],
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
        id: "gap3".to_owned(),
    };
    let resp = handle_task_continue(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["gap3"].state, "pending");
    assert_eq!(
        state.tasks["gap3"].version, 7,
        "task.continue must not change the version"
    );
}

// ---- Gap 4: task.fulfill redelivered duplicate returns 409 ----

#[test]
fn task_fulfill_duplicate_version_returns_409_and_leaves_promise_unchanged() {
    use durable_nats::handler::decode_task_fulfill;
    use serde_json::{json, value::RawValue};

    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "gap4", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "gap4".to_owned(),
        StoredTask {
            id: "gap4".to_owned(),
            state: "acquired".to_owned(),
            version: 5,
            resumes: vec![],
            ttl: Some(5_000),
            pid: Some("p".to_owned()),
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

    let make_fulfill = |version: i32| -> durable_nats::protocol::TaskFulfillData {
        let action_data = json!({"id": "gap4", "state": "resolved", "value": {}});
        let action_req = json!({
            "kind": "promise.settle",
            "head": {"corrId": "a", "version": VERSION},
            "data": action_data
        });
        let outer = json!({ "id": "gap4", "version": version, "action": action_req });
        let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
        decode_task_fulfill(&raw, &make_head("c")).unwrap()
    };

    // First fulfill: must succeed.
    let resp1 =
        durable_nats::tasks::handle_task_fulfill(&mut state, &head, &make_fulfill(5), 1_000);
    let v1 = parse_response(&resp1);
    assert_eq!(v1["head"]["status"], 200);
    assert_eq!(state.tasks["gap4"].state, "fulfilled");
    assert_eq!(state.promises["gap4"].state, "resolved");
    let first_outbox_len = state.messages.len();

    // Second fulfill with the same version (redelivered message): must return 409
    // because the task is now "fulfilled", not "acquired". The promise must not
    // be re-settled and no extra outbox entries must appear.
    let resp2 =
        durable_nats::tasks::handle_task_fulfill(&mut state, &head, &make_fulfill(5), 2_000);
    let v2 = parse_response(&resp2);
    assert_eq!(
        v2["head"]["status"], 409,
        "redelivered fulfill must return 409"
    );
    assert_eq!(
        state.promises["gap4"].state, "resolved",
        "promise state must not change"
    );
    assert_eq!(
        state.messages.len(),
        first_outbox_len,
        "redelivered fulfill must not add extra outbox entries"
    );
}

// ---- Gap 5: task.heartbeat on a task whose ttl is None ----

#[test]
fn task_heartbeat_with_nil_ttl_is_noop() {
    // When ttl is None the handler must not update timeout_at or enqueue a
    // new lease timeout. The branch `if let Some(ttl) = task.ttl` guards both.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "gap5", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "gap5".to_owned(),
        StoredTask {
            id: "gap5".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
            resumes: vec![],
            ttl: None,
            pid: Some("p".to_owned()),
            timeout_at: Some(5_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );
    state.timeouts.clear();

    let data = TaskHeartbeatData {
        pid: "p".to_owned(),
        tasks: vec![HeartbeatItem {
            id: "gap5".to_owned(),
            version: 1,
        }],
    };
    let resp = handle_task_heartbeat(&mut state, &head, &data, 3_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(
        state.tasks["gap5"].timeout_at,
        Some(5_000),
        "timeout_at must not change"
    );
    assert!(
        state.timeouts.is_empty(),
        "no new timeout must be enqueued when ttl is None"
    );
}

// ---- Gap 7: apply_promise_create boundary now == timeout_at ----

#[test]
fn apply_promise_create_boundary_now_equals_timeout_at_no_timer_becomes_rejected_timedout() {
    // now >= timeout_at triggers the immediate-settlement path.
    // At the exact boundary (now == timeout_at) a non-timer promise must become
    // rejected_timedout.
    let mut state = fresh_state();
    let data = PromiseCreateData {
        id: "gap7a".to_owned(),
        timeout_at: Some(5_000),
        param: Value::default(),
        tags: Tags(std::collections::HashMap::new()),
    };
    apply_promise_create(&mut state, &data, 5_000, 5_000);
    assert_eq!(state.promises["gap7a"].state, "rejected_timedout");
    assert!(state.promises["gap7a"].settled_at.is_some());
}

#[test]
fn apply_promise_create_boundary_now_equals_timeout_at_timer_becomes_resolved() {
    let mut state = fresh_state();
    let mut tags = std::collections::HashMap::new();
    tags.insert("workflow:timer".to_owned(), "true".to_owned());
    let data = PromiseCreateData {
        id: "gap7b".to_owned(),
        timeout_at: Some(5_000),
        param: Value::default(),
        tags: Tags(tags),
    };
    apply_promise_create(&mut state, &data, 5_000, 5_000);
    assert_eq!(state.promises["gap7b"].state, "resolved");
    assert!(state.promises["gap7b"].settled_at.is_some());
}

// ---- Gap 8: settle_promise idempotency at the outbox level ----

#[test]
fn settle_promise_twice_does_not_add_duplicate_unblock_or_execute_messages() {
    // Calling apply_promise_settle twice on the same (now-settled) promise
    // must not add a second unblock message for any listener and must not
    // add a second execute message for any callback awaiter.
    let mut state = fresh_state();

    // Create the promise that will be settled.
    let promise_data = PromiseCreateData {
        id: "gap8p".to_owned(),
        timeout_at: Some(10_000),
        param: Value::default(),
        tags: Tags(std::collections::HashMap::new()),
    };
    apply_promise_create(&mut state, &promise_data, 1_000, 1_000);

    // Register a listener so we can count unblock messages.
    state
        .listeners
        .entry("gap8p".to_owned())
        .or_default()
        .push("nats://listener".to_owned());

    // Create an awaiter promise with a task so we can count execute messages.
    create_promise_with_target(&mut state, "gap8-awaiter", "nats://w", 10_000, 1_000);
    state.tasks.get_mut("gap8-awaiter").unwrap().state = "suspended".to_owned();
    state
        .callbacks
        .entry("gap8p".to_owned())
        .or_default()
        .push("gap8-awaiter".to_owned());

    state.messages.clear();

    // First settle.
    let settle = PromiseSettleData {
        id: "gap8p".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let (status1, _) = apply_promise_settle(&mut state, &settle, 2_000);
    assert_eq!(status1, 200);
    assert_eq!(state.promises["gap8p"].state, "resolved");
    let unblock_count_after_first = state
        .messages
        .iter()
        .filter(|m| m.key.starts_with("unblock:gap8p:"))
        .count();
    let execute_count_after_first = state
        .messages
        .iter()
        .filter(|m| m.key == "execute:gap8-awaiter")
        .count();
    assert_eq!(
        unblock_count_after_first, 1,
        "exactly one unblock message after first settle"
    );
    assert_eq!(
        execute_count_after_first, 1,
        "exactly one execute message after first settle"
    );

    // Second settle (idempotent path): apply_promise_settle returns early because
    // is_settled() is true, so no side effects must fire again.
    let (status2, _) = apply_promise_settle(&mut state, &settle, 3_000);
    assert_eq!(status2, 200);
    let unblock_count_after_second = state
        .messages
        .iter()
        .filter(|m| m.key.starts_with("unblock:gap8p:"))
        .count();
    let execute_count_after_second = state
        .messages
        .iter()
        .filter(|m| m.key == "execute:gap8-awaiter")
        .count();
    assert_eq!(
        unblock_count_after_second, unblock_count_after_first,
        "second settle must not add duplicate unblock messages"
    );
    assert_eq!(
        execute_count_after_second, execute_count_after_first,
        "second settle must not add duplicate execute messages"
    );
    assert_eq!(
        state.promises["gap8p"].settled_at,
        Some(2_000),
        "settled_at must not change on second settle"
    );
}

// ---- Gap 8 (settle_promise direct): second settle via settle_promise must not fire side effects again ----

#[test]
fn settle_promise_direct_twice_does_not_double_unblock() {
    // settle_promise does NOT short-circuit on is_settled() -- it always runs.
    // upsert_unblock_msg uses the key "unblock:<pid>:<addr>" which is an upsert,
    // so even if settle_promise is called twice the outbox keeps only one entry.
    let mut state = fresh_state();

    state.promises.insert(
        "sp-direct".to_owned(),
        StoredPromise {
            id: "sp-direct".to_owned(),
            state: "pending".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags: std::collections::HashMap::new(),
            timeout_at: 10_000,
            created_at: 1_000,
            settled_at: None,
            settlement_seq: None,
        },
    );
    state
        .listeners
        .entry("sp-direct".to_owned())
        .or_default()
        .push("nats://listener".to_owned());
    state.messages.clear();

    settle_promise(
        &mut state,
        "sp-direct",
        "resolved",
        Value::default(),
        2_000,
        2_000,
    );
    settle_promise(
        &mut state,
        "sp-direct",
        "resolved",
        Value::default(),
        3_000,
        3_000,
    );

    let count = state
        .messages
        .iter()
        .filter(|m| m.key.starts_with("unblock:sp-direct:"))
        .count();
    assert_eq!(
        count, 1,
        "upsert must keep exactly one unblock message even after two settle_promise calls"
    );
}

// ---- Gap 10: nats_cron round-trip ----

#[test]
fn nats_cron_prepends_zero_seconds_to_five_field_expression() {
    let five = "30 8 * * 1";
    let result = nats_cron(five);
    assert_eq!(
        result, "0 30 8 * * 1",
        "5-field expression must get '0 ' seconds prefix"
    );
}

#[test]
fn nats_cron_passes_through_six_field_expression_unchanged() {
    let six = "0 30 8 * * 1";
    let result = nats_cron(six);
    assert_eq!(
        result, six,
        "6-field expression must pass through unchanged"
    );
}

#[test]
fn parse_cron_accepts_five_field_expression() {
    assert!(
        parse_cron("* * * * *").is_ok(),
        "5-field expression must parse successfully"
    );
}

#[test]
fn parse_cron_accepts_six_field_expression() {
    assert!(
        parse_cron("0 * * * * *").is_ok(),
        "6-field expression must parse successfully"
    );
}

#[test]
fn parse_cron_rejects_invalid_field_count() {
    assert!(
        parse_cron("* * * *").is_err(),
        "4-field expression must be rejected"
    );
    assert!(
        parse_cron("* * * * * * *").is_err(),
        "7-field expression must be rejected"
    );
}
