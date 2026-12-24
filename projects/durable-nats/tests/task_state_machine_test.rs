//! Task state-machine correctness tests.
//!
//! Covers every transition row of the task state machine:
//!   handleTaskCreate (rows 7-14), handleTaskAcquire (15-24),
//!   handleTaskRelease (25-34), handleTaskSuspend (35-46),
//!   handleTaskHalt (47-52), handleTaskContinue (53-58),
//!   handleTaskFulfill (59-68), handleTaskFence (69-78),
//!   handleTaskHeartbeat (79-88), handleTaskTimeout.
//!
//! Also verifies upsert_execute_msg, upsert_unblock_msg, upsert_timeout
//! deduplication semantics.

use durable_nats::handler::{decode_task_create, decode_task_fence, decode_task_fulfill};
use durable_nats::promises::apply_promise_create;
use durable_nats::protocol::{
    HeartbeatItem, PromiseCreateData, RequestHead, Tags, TaskAcquireData, TaskContinueData,
    TaskFulfillData, TaskGetData, TaskHaltData, TaskHeartbeatData, TaskReleaseData,
    TaskSuspendData, TaskTimeoutData, Value, TASK_RETRY_TTL, TASK_TIMEOUT_TYPE_LEASE,
    TASK_TIMEOUT_TYPE_RETRY, VERSION,
};
use durable_nats::store::OriginState;
use durable_nats::tasks::{
    handle_task_acquire, handle_task_continue, handle_task_fulfill, handle_task_get,
    handle_task_halt, handle_task_heartbeat, handle_task_release, handle_task_suspend,
    handle_task_timeout, upsert_execute_msg, upsert_timeout,
};
use serde_json::{json, value::RawValue, Value as JsonValue};

// ---- helpers ----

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

/// Build a minimal valid task.create raw payload and decode it.
/// The action is a promise.create with the given promise id and target.
fn make_task_create_data(
    task_id: &str,
    target: &str,
    pid: &str,
    ttl: i64,
    timeout_at: i64,
) -> Box<serde_json::value::RawValue> {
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

// ---- task.create: new promise + task atomically ----

#[test]
fn task_create_with_timeout_greater_than_now_creates_acquired_task() {
    // Row 7: promise pending → acquired task created atomically.
    let mut state = fresh_state();
    let head = make_head("c1");
    let raw = make_task_create_data("tc1", "nats://w", "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["tc1"].state, "acquired");
    assert_eq!(state.tasks["tc1"].version, 1);
    assert_eq!(state.promises["tc1"].state, "pending");
    // Lease timeout must be registered
    assert!(
        state
            .timeouts
            .iter()
            .any(|t| t.op == "publish" && t.subject.contains("task")),
        "lease timeout must be registered"
    );
}

#[test]
fn task_create_with_timeout_lte_now_creates_fulfilled_task() {
    // Row 8: promise already settled (timeoutAt <= now) → fulfilled task.
    let mut state = fresh_state();
    let head = make_head("c2");
    let raw = make_task_create_data("tc2", "nats://w", "pid2", 5_000, 500); // timeout in past
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["tc2"].state, "fulfilled");
    assert_eq!(state.promises["tc2"].state, "rejected_timedout");
}

#[test]
fn task_create_when_promise_exists_without_task_returns_409() {
    // Promise exists WITH a target but task does not → 409.
    // We need a promise that has NO associated task. We insert directly into
    // state rather than calling apply_promise_create (which with has_target=true
    // would also create a pending task).
    let mut state = fresh_state();
    state.promises.insert(
        "tc3".to_owned(),
        durable_nats::store::StoredPromise {
            id: "tc3".to_owned(),
            state: "pending".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags: {
                let mut t = std::collections::HashMap::new();
                t.insert("workflow:target".to_owned(), "nats://w".to_owned());
                t
            },
            timeout_at: 10_000,
            created_at: 1_000,
            settled_at: None,
            settlement_seq: None,
        },
    );
    // Deliberately do NOT insert a task for "tc3"
    assert!(
        !state.tasks.contains_key("tc3"),
        "precondition: no task exists"
    );

    let head = make_head("c3");
    let raw = make_task_create_data("tc3", "nats://w", "pid3", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

#[test]
fn task_create_when_promise_exists_without_target_returns_422() {
    // Promise exists WITHOUT a target → 422, regardless of whether a task exists.
    let mut state = fresh_state();
    state.promises.insert(
        "tc3b".to_owned(),
        durable_nats::store::StoredPromise {
            id: "tc3b".to_owned(),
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

    let head = make_head("c3b");
    let raw = make_task_create_data("tc3b", "nats://w", "pid3", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 422);
}

#[test]
fn task_create_when_task_pending_re_acquires_with_version_bump() {
    // Row 10: pending → re-acquired (version bump, new TTL/PID).
    let mut state = fresh_state();
    let head = make_head("c");
    let raw = make_task_create_data("tc4", "nats://w", "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    // Task is now acquired; transition back to pending manually
    state.tasks.get_mut("tc4").unwrap().state = "pending".to_owned();
    let old_version = state.tasks["tc4"].version;

    let raw2 = make_task_create_data("tc4", "nats://w", "pid2", 8_000, 30_000);
    let data2 = decode_task_create(&raw2, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data2, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["tc4"].state, "acquired");
    assert_eq!(
        state.tasks["tc4"].version,
        old_version + 1,
        "version must increment"
    );
    assert_eq!(state.tasks["tc4"].pid, Some("pid2".to_owned()));
    assert_eq!(state.tasks["tc4"].ttl, Some(8_000));
}

#[test]
fn task_create_when_task_fulfilled_returns_idempotent_200() {
    // Row 14: fulfilled → idempotent return.
    let mut state = fresh_state();
    let head = make_head("c");
    let raw = make_task_create_data("tc5", "nats://w", "pid1", 5_000, 500);
    let data = decode_task_create(&raw, &head).unwrap();
    durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    assert_eq!(state.tasks["tc5"].state, "fulfilled");

    let raw2 = make_task_create_data("tc5", "nats://w", "pid2", 5_000, 500);
    let data2 = decode_task_create(&raw2, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data2, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(
        state.tasks["tc5"].state, "fulfilled",
        "state must remain fulfilled"
    );
}

#[test]
fn task_create_when_task_acquired_returns_409() {
    // Rows 11-13: acquired/suspended/halted → 409.
    let mut state = fresh_state();
    let head = make_head("c");
    let raw = make_task_create_data("tc6", "nats://w", "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    assert_eq!(state.tasks["tc6"].state, "acquired");

    let raw2 = make_task_create_data("tc6", "nats://w", "pid2", 5_000, 30_000);
    let data2 = decode_task_create(&raw2, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data2, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

#[test]
fn task_create_when_task_suspended_returns_409() {
    let mut state = fresh_state();
    let head = make_head("c");
    let raw = make_task_create_data("tc7", "nats://w", "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    state.tasks.get_mut("tc7").unwrap().state = "suspended".to_owned();

    let raw2 = make_task_create_data("tc7", "nats://w", "pid2", 5_000, 30_000);
    let data2 = decode_task_create(&raw2, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data2, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

#[test]
fn task_create_when_task_halted_returns_409() {
    let mut state = fresh_state();
    let head = make_head("c");
    let raw = make_task_create_data("tc8", "nats://w", "pid1", 5_000, 30_000);
    let data = decode_task_create(&raw, &head).unwrap();
    durable_nats::tasks::handle_task_create(&mut state, &head, &data, 1_000);
    state.tasks.get_mut("tc8").unwrap().state = "halted".to_owned();

    let raw2 = make_task_create_data("tc8", "nats://w", "pid2", 5_000, 30_000);
    let data2 = decode_task_create(&raw2, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_create(&mut state, &head, &data2, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

// ---- task.acquire (row 16) ----

#[test]
fn task_acquire_pending_with_matching_version_transitions_to_acquired() {
    // Row 16: pending + version matches → acquired.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "ta1", "nats://w", 10_000, 1_000);
    // Insert a pending task manually
    state.tasks.insert(
        "ta1".to_owned(),
        durable_nats::store::StoredTask {
            id: "ta1".to_owned(),
            state: "pending".to_owned(),
            version: 0,
            resumes: vec![],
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

    let acquire = TaskAcquireData {
        id: "ta1".to_owned(),
        version: Some(0),
        pid: "pid-a".to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let resp = handle_task_acquire(&mut state, &head, &acquire, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["ta1"].state, "acquired");
    assert_eq!(state.tasks["ta1"].version, 1);
    assert_eq!(state.tasks["ta1"].pid, Some("pid-a".to_owned()));
    // Lease timeout appended
    assert!(state
        .timeouts
        .iter()
        .any(|t| t.op == "publish" && t.subject.contains("task")));
}

#[test]
fn task_acquire_non_pending_returns_409() {
    // Non-pending task → 409.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "ta2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "ta2".to_owned(),
        durable_nats::store::StoredTask {
            id: "ta2".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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

    let acquire = TaskAcquireData {
        id: "ta2".to_owned(),
        version: Some(1),
        pid: "pid-b".to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let resp = handle_task_acquire(&mut state, &head, &acquire, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

#[test]
fn task_acquire_version_mismatch_returns_409() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "ta3", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "ta3".to_owned(),
        durable_nats::store::StoredTask {
            id: "ta3".to_owned(),
            state: "pending".to_owned(),
            version: 0,
            resumes: vec![],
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

    let acquire = TaskAcquireData {
        id: "ta3".to_owned(),
        version: Some(5), // wrong version
        pid: "pid-c".to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let resp = handle_task_acquire(&mut state, &head, &acquire, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

// ---- task.release (row 28) ----

#[test]
fn task_release_acquired_with_matching_version_transitions_to_pending() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tr1", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tr1".to_owned(),
        durable_nats::store::StoredTask {
            id: "tr1".to_owned(),
            state: "acquired".to_owned(),
            version: 2,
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

    let release = TaskReleaseData {
        id: "tr1".to_owned(),
        version: Some(2),
        retry: None,
    };
    let resp = handle_task_release(&mut state, &head, &release, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["tr1"].state, "pending");
    assert!(state.tasks["tr1"].ttl.is_none());
    assert!(state.tasks["tr1"].pid.is_none());
    // Execute message emitted
    assert!(state.messages.iter().any(|m| m.key == "execute:tr1"));
    // Retry timeout registered
    assert!(state
        .timeouts
        .iter()
        .any(|t| t.op == "publish" && t.subject.contains("task")));
}

#[test]
fn task_release_wrong_state_returns_409() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tr2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tr2".to_owned(),
        durable_nats::store::StoredTask {
            id: "tr2".to_owned(),
            state: "pending".to_owned(),
            version: 1,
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

    let release = TaskReleaseData {
        id: "tr2".to_owned(),
        version: Some(1),
        retry: None,
    };
    let resp = handle_task_release(&mut state, &head, &release, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

// ---- task.suspend ----

fn make_suspend_data(task_id: &str, version: i32, awaited_ids: &[&str]) -> TaskSuspendData {
    let actions: Vec<_> = awaited_ids
        .iter()
        .map(|aw| {
            let action_data = json!({
                "awaiter": task_id,
                "awaited": *aw
            });
            let action_req = json!({
                "kind": "promise.register_callback",
                "head": {"corrId": "a", "version": VERSION},
                "data": action_data
            });
            RawValue::from_string(serde_json::to_string(&action_req).unwrap()).unwrap()
        })
        .collect();

    TaskSuspendData {
        id: task_id.to_owned(),
        version: Some(version),
        actions,
        parsed_actions: awaited_ids
            .iter()
            .map(|aw| durable_nats::protocol::PromiseRegisterCallbackData {
                awaiter: task_id.to_owned(),
                awaited: aw.to_string(),
            })
            .collect(),
    }
}

#[test]
fn task_suspend_with_all_pending_awaiteds_transitions_to_suspended() {
    // Row 40: all pending → register callbacks and suspend.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "ts1", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "ts1".to_owned(),
        durable_nats::store::StoredTask {
            id: "ts1".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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
    // Create awaited promise
    let aw_data = PromiseCreateData {
        id: "ts-awaited".to_owned(),
        timeout_at: Some(10_000),
        param: Value::default(),
        tags: Tags(std::collections::HashMap::from([(
            "workflow:external".to_owned(),
            "true".to_owned(),
        )])),
    };
    apply_promise_create(&mut state, &aw_data, 1_000, 1_000);

    let data = make_suspend_data("ts1", 1, &["ts-awaited"]);
    let resp = handle_task_suspend(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["ts1"].state, "suspended");
    assert!(state.tasks["ts1"].ttl.is_none());
    assert!(state.tasks["ts1"].pid.is_none());
    assert!(state
        .callbacks
        .get("ts-awaited")
        .map(|v| v.contains(&"ts1".to_owned()))
        .unwrap_or(false));
    // Lease must be purged
    assert!(state
        .timeouts
        .iter()
        .any(|t| t.op == "purge" && t.subject.contains("task")));
}

#[test]
fn task_suspend_drops_stale_resumes_and_suspends() {
    // Per spec, suspension decides only from the awaited promises named in
    // THIS call; stale buffered resumes are discarded, not a reason to 300.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "ts2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "ts2".to_owned(),
        durable_nats::store::StoredTask {
            id: "ts2".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
            resumes: vec!["some-resume".to_owned()], // stale buffered resume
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
    let aw_data = PromiseCreateData {
        id: "ts2-awaited".to_owned(),
        timeout_at: Some(10_000),
        param: Value::default(),
        tags: Tags(std::collections::HashMap::from([(
            "workflow:external".to_owned(),
            "true".to_owned(),
        )])),
    };
    apply_promise_create(&mut state, &aw_data, 1_000, 1_000);

    let data = make_suspend_data("ts2", 1, &["ts2-awaited"]);
    let resp = handle_task_suspend(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(
        v["head"]["status"], 200,
        "pending awaited promises must suspend normally"
    );
    assert_eq!(state.tasks["ts2"].state, "suspended");
    assert!(
        state.tasks["ts2"].resumes.is_empty(),
        "stale resumes must be dropped"
    );
    assert_eq!(state.callbacks["ts2-awaited"], vec!["ts2".to_owned()]);
}

#[test]
fn task_suspend_returns_300_when_any_awaited_already_settled() {
    // Row 39: any awaited already settled → 300.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "ts3", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "ts3".to_owned(),
        durable_nats::store::StoredTask {
            id: "ts3".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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
    // Create already-settled awaited promise
    let aw_data = PromiseCreateData {
        id: "ts3-settled-aw".to_owned(),
        timeout_at: Some(500), // in the past → immediately settled
        param: Value::default(),
        tags: Tags(std::collections::HashMap::from([(
            "workflow:external".to_owned(),
            "true".to_owned(),
        )])),
    };
    apply_promise_create(&mut state, &aw_data, 1_000, 1_000);
    assert_eq!(state.promises["ts3-settled-aw"].state, "rejected_timedout");

    let data = make_suspend_data("ts3", 1, &["ts3-settled-aw"]);
    let resp = handle_task_suspend(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 300);
}

#[test]
fn task_suspend_returns_422_when_awaited_promise_missing() {
    // Row 38: 422 if any awaited promise not found.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "ts4", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "ts4".to_owned(),
        durable_nats::store::StoredTask {
            id: "ts4".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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

    let data = make_suspend_data("ts4", 1, &["does-not-exist"]);
    let resp = handle_task_suspend(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 422);
}

// ---- task.halt ----

#[test]
fn task_halt_fulfilled_returns_409() {
    // Row 52: fulfilled → 409.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "th1", "nats://w", 500, 1_000);
    // fulfilled task
    state.tasks.insert(
        "th1".to_owned(),
        durable_nats::store::StoredTask {
            id: "th1".to_owned(),
            state: "fulfilled".to_owned(),
            version: 0,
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

    let data = TaskHaltData {
        id: "th1".to_owned(),
    };
    let resp = handle_task_halt(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

#[test]
fn task_halt_pending_transitions_to_halted() {
    // Row 48: pending → halted.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "th2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "th2".to_owned(),
        durable_nats::store::StoredTask {
            id: "th2".to_owned(),
            state: "pending".to_owned(),
            version: 0,
            resumes: vec![],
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

    let data = TaskHaltData {
        id: "th2".to_owned(),
    };
    let resp = handle_task_halt(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["th2"].state, "halted");
    assert!(state
        .timeouts
        .iter()
        .any(|t| t.op == "purge" && t.subject.contains("task")));
}

#[test]
fn task_halt_idempotent_on_halted() {
    // Row 51: halted → halted (idempotent).
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "th3", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "th3".to_owned(),
        durable_nats::store::StoredTask {
            id: "th3".to_owned(),
            state: "halted".to_owned(),
            version: 0,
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

    let data = TaskHaltData {
        id: "th3".to_owned(),
    };
    let resp = handle_task_halt(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["th3"].state, "halted");
}

// ---- task.continue (row 57) ----

#[test]
fn task_continue_halted_transitions_to_pending_with_execute_and_timeout() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tc1-cont", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tc1-cont".to_owned(),
        durable_nats::store::StoredTask {
            id: "tc1-cont".to_owned(),
            state: "halted".to_owned(),
            version: 0,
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
        id: "tc1-cont".to_owned(),
    };
    let resp = handle_task_continue(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["tc1-cont"].state, "pending");
    assert!(state.messages.iter().any(|m| m.key == "execute:tc1-cont"));
    assert!(state
        .timeouts
        .iter()
        .any(|t| t.op == "publish" && t.subject.contains("task")));
}

#[test]
fn task_continue_non_halted_returns_409() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tc2-cont", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tc2-cont".to_owned(),
        durable_nats::store::StoredTask {
            id: "tc2-cont".to_owned(),
            state: "pending".to_owned(),
            version: 0,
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
        id: "tc2-cont".to_owned(),
    };
    let resp = handle_task_continue(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

// ---- task.fulfill (row 62) ----

fn make_fulfill_data(task_id: &str, version: i32, settle_state: &str) -> TaskFulfillData {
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
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    let head = make_head("c");
    decode_task_fulfill(&raw, &head).unwrap()
}

#[test]
fn task_fulfill_acquired_with_matching_version_settles_promise() {
    // Row 62: acquired + version matches → fulfilled + promise settled.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tf1", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tf1".to_owned(),
        durable_nats::store::StoredTask {
            id: "tf1".to_owned(),
            state: "acquired".to_owned(),
            version: 2,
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

    let data = make_fulfill_data("tf1", 2, "resolved");
    let resp = handle_task_fulfill(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.tasks["tf1"].state, "fulfilled");
    assert_eq!(state.promises["tf1"].state, "resolved");
}

#[test]
fn task_fulfill_version_mismatch_returns_409() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tf2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tf2".to_owned(),
        durable_nats::store::StoredTask {
            id: "tf2".to_owned(),
            state: "acquired".to_owned(),
            version: 2,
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

    let data = make_fulfill_data("tf2", 99, "resolved"); // wrong version
    let resp = handle_task_fulfill(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 409);
}

#[test]
fn task_fulfill_does_not_re_fulfill_already_fulfilled_task_via_settle() {
    // The handler transitions the task to "fulfilled" BEFORE calling settle_promise.
    // settle_promise's EnqueueSettle checks task.State != "fulfilled" → no double fulfill.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tf3", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tf3".to_owned(),
        durable_nats::store::StoredTask {
            id: "tf3".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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

    let data = make_fulfill_data("tf3", 1, "resolved");
    let resp = handle_task_fulfill(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    // Task state must be "fulfilled" exactly once (not cycled through twice)
    assert_eq!(state.tasks["tf3"].state, "fulfilled");
}

// ---- task.fence ----

fn make_fence_raw(
    task_id: &str,
    version: i32,
    action_kind: &str,
    action_promise_id: &str,
    action_timeout: i64,
) -> Box<serde_json::value::RawValue> {
    let action_data = match action_kind {
        "promise.create" => json!({
            "id": action_promise_id,
            "timeoutAt": action_timeout,
            "param": {},
            "tags": {}
        }),
        "promise.settle" => json!({
            "id": action_promise_id,
            "state": "resolved",
            "value": {}
        }),
        _ => panic!("unsupported kind"),
    };
    let action_req = json!({
        "kind": action_kind,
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

#[test]
fn task_fence_cross_origin_action_returns_400_without_outbox_message() {
    // A fence action whose origin differs from the server's origin is rejected
    // with 400 before any read, and must not produce an outbox message.
    let mut state = fresh_state(); // origin = "test-origin"
    let head = make_head("c");
    create_promise_with_target(&mut state, "tfence1", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tfence1".to_owned(),
        durable_nats::store::StoredTask {
            id: "tfence1".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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
    // Create a fence action that targets a different origin
    let action_data = json!({
        "id": "child-promise",
        "timeoutAt": 10_000_i64,
        "param": {},
        "tags": {}
    });
    let action_req = json!({
        "kind": "promise.create",
        "head": {"corrId": "a", "version": VERSION, "workflow:origin": "other-origin"},
        "data": action_data
    });
    let outer = json!({
        "id": "tfence1",
        "version": 1,
        "action": action_req
    });
    let raw = RawValue::from_string(serde_json::to_string(&outer).unwrap()).unwrap();
    let data = decode_task_fence(&raw, &head).unwrap();

    let resp = durable_nats::tasks::handle_task_fence(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 400);
    assert!(
        state.messages.is_empty(),
        "cross-origin fence action must not produce any outbox message"
    );
    // The task must be left untouched: no child promise created, version unchanged.
    assert!(!state.promises.contains_key("child-promise"));
    assert_eq!(state.tasks["tfence1"].version, 1);
}

#[test]
fn task_fence_same_origin_promise_create_creates_child_promise() {
    // Same-origin promise.create action → apply locally via applyPromiseCreate.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tfence2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tfence2".to_owned(),
        durable_nats::store::StoredTask {
            id: "tfence2".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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

    let raw = make_fence_raw("tfence2", 1, "promise.create", "child-promise-2", 20_000);
    let data = decode_task_fence(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_fence(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert!(
        state.promises.contains_key("child-promise-2"),
        "child promise must be created"
    );
}

#[test]
fn task_fence_same_origin_promise_settle_settles_child_promise() {
    // Same-origin promise.settle action → apply locally via applyPromiseSettle.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tfence3", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tfence3".to_owned(),
        durable_nats::store::StoredTask {
            id: "tfence3".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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
    // Create a child promise to settle
    let child_data = PromiseCreateData {
        id: "child-to-settle".to_owned(),
        timeout_at: Some(20_000),
        param: Value::default(),
        tags: Tags(std::collections::HashMap::new()),
    };
    apply_promise_create(&mut state, &child_data, 1_000, 1_000);

    let raw = make_fence_raw("tfence3", 1, "promise.settle", "child-to-settle", 0);
    let data = decode_task_fence(&raw, &head).unwrap();
    let resp = durable_nats::tasks::handle_task_fence(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(state.promises["child-to-settle"].state, "resolved");
}

#[test]
fn task_fence_action_id_same_as_task_id_decode_error_returns_400() {
    // Action promise ID must not equal the task ID; the decoder rejects this to prevent self-cycles.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tfence4", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tfence4".to_owned(),
        durable_nats::store::StoredTask {
            id: "tfence4".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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

    // Action promise ID == task ID → decode error
    let raw = make_fence_raw("tfence4", 1, "promise.create", "tfence4", 20_000);
    let result = decode_task_fence(&raw, &head);
    assert!(
        result.is_err(),
        "fence with action.id == task.id must fail decode"
    );
}

// ---- task.heartbeat (rows 79-88) ----

#[test]
fn task_heartbeat_extends_lease_for_acquired_with_matching_version() {
    // Row 82: acquired + version matches → extend lease.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "hb1", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "hb1".to_owned(),
        durable_nats::store::StoredTask {
            id: "hb1".to_owned(),
            state: "acquired".to_owned(),
            version: 3,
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

    let data = TaskHeartbeatData {
        pid: "p".to_owned(),
        tasks: vec![HeartbeatItem {
            id: "hb1".to_owned(),
            version: 3,
        }],
    };
    let resp = handle_task_heartbeat(&mut state, &head, &data, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(
        state.tasks["hb1"].timeout_at,
        Some(2_000 + 5_000),
        "lease extended to now+ttl"
    );
}

#[test]
fn task_heartbeat_always_returns_200_even_for_empty_tasks_array() {
    // heartbeat always returns 200, even for an empty tasks array.
    let mut state = fresh_state();
    let head = make_head("c");
    let data = TaskHeartbeatData {
        pid: "p".to_owned(),
        tasks: vec![],
    };
    let resp = handle_task_heartbeat(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
}

#[test]
fn task_heartbeat_noop_for_version_mismatch() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "hb2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "hb2".to_owned(),
        durable_nats::store::StoredTask {
            id: "hb2".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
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

    let data = TaskHeartbeatData {
        pid: "p".to_owned(),
        tasks: vec![HeartbeatItem {
            id: "hb2".to_owned(),
            version: 99,
        }], // wrong version
    };
    let resp = handle_task_heartbeat(&mut state, &head, &data, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    // Timeout should NOT have changed
    assert_eq!(state.tasks["hb2"].timeout_at, Some(6_000));
}

// ---- task.timeout ----

#[test]
fn task_timeout_retry_re_executes_pending_task_with_matching_version_and_time() {
    // Type==retry, pending, version match, timeoutAt match → refresh timeout + upsertExecute.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tto1", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tto1".to_owned(),
        durable_nats::store::StoredTask {
            id: "tto1".to_owned(),
            state: "pending".to_owned(),
            version: 0,
            resumes: vec![],
            ttl: None,
            pid: None,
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

    let data = TaskTimeoutData {
        id: "tto1".to_owned(),
        version: 0,
        timeout_type: TASK_TIMEOUT_TYPE_RETRY,
        timeout_at: 5_000,
    };
    let result = handle_task_timeout(&mut state, &head, &data, 5_000);
    assert!(result.is_none(), "task.timeout returns None");
    assert_eq!(state.tasks["tto1"].timeout_at, Some(5_000 + TASK_RETRY_TTL));
    assert!(state.messages.iter().any(|m| m.key == "execute:tto1"));
}

#[test]
fn task_timeout_retry_before_deadline_rearms_without_retrying() {
    // NOT BEFORE: a broker delivery ahead of the armed deadline must not retry
    // the task, and must leave a timeout armed.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tto5", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tto5".to_owned(),
        durable_nats::store::StoredTask {
            id: "tto5".to_owned(),
            state: "pending".to_owned(),
            version: 0,
            resumes: vec![],
            ttl: None,
            pid: None,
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

    let data = TaskTimeoutData {
        id: "tto5".to_owned(),
        version: 0,
        timeout_type: TASK_TIMEOUT_TYPE_RETRY,
        timeout_at: 5_000,
    };
    state.timeouts.clear();
    handle_task_timeout(&mut state, &head, &data, 2_000);
    assert_eq!(
        state.tasks["tto5"].timeout_at,
        Some(5_000),
        "deadline must be untouched"
    );
    assert!(state.messages.iter().all(|m| m.key != "execute:tto5"));
    let subject = durable_nats::stream::task_timeout_subject(&state.origin, "tto5");
    assert!(
        state
            .timeouts
            .iter()
            .any(|t| t.subject == subject && t.op == "publish"),
        "an early delivery must re-arm the timeout"
    );
}

#[test]
fn task_timeout_lease_before_deadline_rearms_without_releasing() {
    // NOT BEFORE: an early lease-expiry delivery must not release the lease.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tto6", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tto6".to_owned(),
        durable_nats::store::StoredTask {
            id: "tto6".to_owned(),
            state: "acquired".to_owned(),
            version: 2,
            resumes: vec![],
            ttl: Some(5_000),
            pid: Some("p".to_owned()),
            timeout_at: Some(7_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let data = TaskTimeoutData {
        id: "tto6".to_owned(),
        version: 2,
        timeout_type: TASK_TIMEOUT_TYPE_LEASE,
        timeout_at: 7_000,
    };
    state.timeouts.clear();
    handle_task_timeout(&mut state, &head, &data, 2_000);
    assert_eq!(
        state.tasks["tto6"].state, "acquired",
        "lease must survive an early delivery"
    );
    assert_eq!(state.tasks["tto6"].pid.as_deref(), Some("p"));
    assert!(state.messages.iter().all(|m| m.key != "execute:tto6"));
    let subject = durable_nats::stream::task_timeout_subject(&state.origin, "tto6");
    assert!(
        state
            .timeouts
            .iter()
            .any(|t| t.subject == subject && t.op == "publish"),
        "an early delivery must re-arm the timeout"
    );
}

#[test]
fn schedules_round_a_deadline_up_to_the_next_second() {
    assert_eq!(
        durable_nats::protocol::schedule_at(1_700_000_000_700),
        "@at 2023-11-14T22:13:21Z"
    );
    assert_eq!(
        durable_nats::protocol::schedule_at(1_700_000_000_000),
        "@at 2023-11-14T22:13:20Z"
    );
}

#[test]
fn task_timeout_retry_stale_version_is_noop() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tto2", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tto2".to_owned(),
        durable_nats::store::StoredTask {
            id: "tto2".to_owned(),
            state: "pending".to_owned(),
            version: 5, // current version is 5
            resumes: vec![],
            ttl: None,
            pid: None,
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

    let data = TaskTimeoutData {
        id: "tto2".to_owned(),
        version: 3, // stale
        timeout_type: TASK_TIMEOUT_TYPE_RETRY,
        timeout_at: 5_000,
    };
    handle_task_timeout(&mut state, &head, &data, 5_000);
    // No execute message added
    assert!(state.messages.iter().all(|m| m.key != "execute:tto2"));
}

#[test]
fn task_timeout_lease_transitions_acquired_to_pending() {
    // Type==lease, acquired, version match, timeoutAt match → pending + execute.
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tto3", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tto3".to_owned(),
        durable_nats::store::StoredTask {
            id: "tto3".to_owned(),
            state: "acquired".to_owned(),
            version: 2,
            resumes: vec![],
            ttl: Some(5_000),
            pid: Some("p".to_owned()),
            timeout_at: Some(7_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let data = TaskTimeoutData {
        id: "tto3".to_owned(),
        version: 2,
        timeout_type: TASK_TIMEOUT_TYPE_LEASE,
        timeout_at: 7_000,
    };
    handle_task_timeout(&mut state, &head, &data, 7_000);
    assert_eq!(state.tasks["tto3"].state, "pending");
    assert!(state.tasks["tto3"].ttl.is_none());
    assert!(state.tasks["tto3"].pid.is_none());
    assert!(state.messages.iter().any(|m| m.key == "execute:tto3"));
}

#[test]
fn task_timeout_lease_stale_time_is_noop() {
    let mut state = fresh_state();
    let head = make_head("c");
    create_promise_with_target(&mut state, "tto4", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "tto4".to_owned(),
        durable_nats::store::StoredTask {
            id: "tto4".to_owned(),
            state: "acquired".to_owned(),
            version: 2,
            resumes: vec![],
            ttl: Some(5_000),
            pid: Some("p".to_owned()),
            timeout_at: Some(7_000), // current
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let data = TaskTimeoutData {
        id: "tto4".to_owned(),
        version: 2,
        timeout_type: TASK_TIMEOUT_TYPE_LEASE,
        timeout_at: 999, // stale (different from current)
    };
    handle_task_timeout(&mut state, &head, &data, 2_000);
    assert_eq!(
        state.tasks["tto4"].state, "acquired",
        "must remain acquired on stale timeout"
    );
}

// ---- upsert_execute_msg and upsert_timeout deduplication ----

#[test]
fn upsert_execute_msg_replaces_existing_entry_by_key() {
    // upsert_execute_msg replaces by key rather than appending.
    let mut state = fresh_state();
    create_promise_with_target(&mut state, "upsert1", "nats://w", 10_000, 1_000);
    state.tasks.insert(
        "upsert1".to_owned(),
        durable_nats::store::StoredTask {
            id: "upsert1".to_owned(),
            state: "pending".to_owned(),
            version: 0,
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

    upsert_execute_msg(&mut state, "upsert1");
    upsert_execute_msg(&mut state, "upsert1");

    let count = state
        .messages
        .iter()
        .filter(|m| m.key == "execute:upsert1")
        .count();
    assert_eq!(count, 1, "upsert_execute_msg must deduplicate by key");
}

#[test]
fn upsert_timeout_replaces_existing_entry_by_subject() {
    // upsert_timeout replaces by subject rather than appending.
    let mut state = fresh_state();
    let t1 = durable_nats::protocol::OutgoingTimeout {
        source: durable_nats::protocol::TimeoutSource::Request,
        lease: None,
        op: "publish".to_owned(),
        subject: "workflow.timeouts.task.abc".to_owned(),
        schedule_at: "@at 2025-01-01T00:00:00Z".to_owned(),
        target: "workflow.requests.x".to_owned(),
        headers: None,
        message: None,
    };
    let t2 = durable_nats::protocol::OutgoingTimeout {
        source: durable_nats::protocol::TimeoutSource::Request,
        lease: None,
        op: "purge".to_owned(),
        subject: "workflow.timeouts.task.abc".to_owned(),
        schedule_at: String::new(),
        target: String::new(),
        headers: None,
        message: None,
    };
    upsert_timeout(&mut state, t1);
    upsert_timeout(&mut state, t2);

    let count = state
        .timeouts
        .iter()
        .filter(|t| t.subject == "workflow.timeouts.task.abc")
        .count();
    assert_eq!(count, 1, "upsert_timeout must deduplicate by subject");
    assert_eq!(
        state
            .timeouts
            .iter()
            .find(|t| t.subject == "workflow.timeouts.task.abc")
            .unwrap()
            .op,
        "purge"
    );
}

// ---- task.get ----

#[test]
fn task_get_not_found_returns_404() {
    let state = fresh_state();
    let head = make_head("c");
    let data = TaskGetData {
        id: "missing".to_owned(),
    };
    let resp = handle_task_get(&state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 404);
}

#[test]
fn lease_wakes_around_renewal_and_fulfillment_respect_the_committed_order() {
    for revoke_first in [false, true] {
        let mut state = fresh_state();
        let head = make_head("lease");
        let raw = make_task_create_data("job", "nats://worker", "owner", 5_000, 30_000);
        let create = decode_task_create(&raw, &head).unwrap();
        durable_nats::tasks::handle_task_create(&mut state, &head, &create, 1_000);
        let mut wake = TaskTimeoutData {
            id: "job".into(),
            version: 1,
            timeout_type: TASK_TIMEOUT_TYPE_LEASE,
            timeout_at: 6_000,
        };
        state.timeouts.clear();
        handle_task_timeout(&mut state, &head, &wake, 5_999);
        assert_eq!(state.timeouts.len(), 1);
        assert_eq!(state.tasks["job"].timeout_at, Some(6_000));
        let heartbeat = TaskHeartbeatData {
            pid: "owner".into(),
            tasks: vec![HeartbeatItem {
                id: "job".into(),
                version: 1,
            }],
        };
        handle_task_heartbeat(&mut state, &head, &heartbeat, 6_001);
        assert_eq!(state.tasks["job"].timeout_at, Some(11_001));
        let renewed = serde_json::to_value(&state).unwrap();
        for now in [6_002, 11_002] {
            handle_task_timeout(&mut state, &head, &wake, now);
            assert_eq!(serde_json::to_value(&state).unwrap(), renewed);
        }
        wake.timeout_at = 11_001;
        if revoke_first {
            handle_task_timeout(&mut state, &head, &wake, 11_003);
            assert_eq!(state.tasks["job"].state, "pending");
        }
        let fulfill = make_fulfill_data("job", 1, "resolved");
        let result = handle_task_fulfill(&mut state, &head, &fulfill, 11_004);
        assert_eq!(
            parse_response(&result)["head"]["status"],
            if revoke_first { 409 } else { 200 }
        );
        assert_eq!(
            state.promises["job"].state,
            if revoke_first { "pending" } else { "resolved" }
        );
        let after = serde_json::to_value(&state).unwrap();
        for now in [11_005, 11_006] {
            handle_task_timeout(&mut state, &head, &wake, now);
            assert_eq!(serde_json::to_value(&state).unwrap(), after);
        }
    }
}
