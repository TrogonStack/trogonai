//! Durable task attempt accounting across acquisition, release, lease loss,
//! suspension, resume and pre-change records.

use durable_nats::connectrpc::stored_task_to_proto;
use durable_nats::handler::decode_task_create;
use durable_nats::promises::{apply_promise_create, settle_promise};
use durable_nats::protocol::{
    PromiseCreateData, PromiseRegisterCallbackData, RequestHead, Tags, TaskAcquireData,
    TaskContinueData, TaskHaltData, TaskReleaseData, TaskSuspendData, TaskTimeoutData, Value,
    TASK_TIMEOUT_TYPE_LEASE, VERSION,
};
use durable_nats::store::{OriginState, StoredTask};
use durable_nats::tasks::{
    handle_task_acquire, handle_task_continue, handle_task_create, handle_task_halt,
    handle_task_release, handle_task_suspend, handle_task_timeout,
};
use serde_json::{json, value::RawValue, Value as JsonValue};

fn head() -> RequestHead {
    RequestHead {
        corr_id: "attempt-test".to_owned(),
        version: VERSION.to_owned(),
        origin: String::new(),
        debug_time: None,
    }
}

fn task_create_raw(id: &str, timeout_at: i64) -> Box<RawValue> {
    let action = json!({
        "id": id,
        "timeoutAt": timeout_at,
        "param": {},
        "tags": {"workflow:target": "nats://workers/main"}
    });
    let request = json!({
        "kind": "promise.create",
        "head": {"corrId": "action", "version": VERSION},
        "data": action
    });
    let outer = json!({"pid": "worker-1", "ttl": 5_000, "action": request});
    RawValue::from_string(outer.to_string()).unwrap()
}

fn create_task(state: &mut OriginState, id: &str, now: i64) -> i32 {
    let raw = task_create_raw(id, 30_000);
    let data = decode_task_create(&raw, &head()).unwrap();
    let response = handle_task_create(state, &head(), &data, now);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");
    state.tasks[id].version
}

fn acquire(state: &mut OriginState, id: &str, version: i32, now: i64) -> JsonValue {
    let data = TaskAcquireData {
        id: id.to_owned(),
        version: Some(version),
        pid: "worker-2".to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let response = handle_task_acquire(state, &head(), &data, now);
    serde_json::from_slice(&response).unwrap()
}

fn release(state: &mut OriginState, id: &str, version: i32, now: i64) {
    let data = TaskReleaseData {
        id: id.to_owned(),
        version: Some(version),
        retry: None,
    };
    let response = handle_task_release(state, &head(), &data, now);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");
}

fn create_external(state: &mut OriginState, id: &str, now: i64) {
    let mut tags = std::collections::HashMap::new();
    tags.insert("workflow:external".to_owned(), "true".to_owned());
    let data = PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(30_000),
        param: Value::default(),
        tags: Tags(tags),
    };
    apply_promise_create(state, &data, now, now);
}

#[test]
fn first_acquisition_starts_attempt_one() {
    let mut state = OriginState::new("origin-a");
    create_task(&mut state, "t1", 1_000);
    assert_eq!(state.tasks["t1"].attempt, Some(1));
    assert!(!state.tasks["t1"].attempt_ended);
}

#[test]
fn release_then_acquire_starts_next_attempt() {
    let mut state = OriginState::new("origin-a");
    let version = create_task(&mut state, "t1", 1_000);

    release(&mut state, "t1", version, 2_000);
    assert_eq!(state.tasks["t1"].attempt, Some(1));
    assert!(state.tasks["t1"].attempt_ended);

    let body = acquire(&mut state, "t1", version, 3_000);
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(body["data"]["task"]["attempt"], 2);
    assert_eq!(state.tasks["t1"].attempt, Some(2));
    assert!(!state.tasks["t1"].attempt_ended);
}

#[test]
fn lease_expiry_then_acquire_starts_next_attempt() {
    let mut state = OriginState::new("origin-a");
    let version = create_task(&mut state, "t1", 1_000);
    let timeout_at = state.tasks["t1"].timeout_at.unwrap();

    let data = TaskTimeoutData {
        id: "t1".to_owned(),
        version,
        timeout_type: TASK_TIMEOUT_TYPE_LEASE,
        timeout_at,
    };
    handle_task_timeout(&mut state, &head(), &data, timeout_at);
    assert_eq!(state.tasks["t1"].state, "pending");
    assert!(state.tasks["t1"].attempt_ended);

    let body = acquire(&mut state, "t1", version, timeout_at + 1);
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(body["data"]["task"]["attempt"], 2);
}

#[test]
fn suspend_resume_keeps_same_attempt() {
    let mut state = OriginState::new("origin-a");
    let version = create_task(&mut state, "t1", 1_000);
    create_external(&mut state, "ext", 1_000);

    let suspend = TaskSuspendData {
        id: "t1".to_owned(),
        version: Some(version),
        actions: Vec::new(),
        parsed_actions: vec![PromiseRegisterCallbackData {
            awaiter: "t1".to_owned(),
            awaited: "ext".to_owned(),
        }],
    };
    let response = handle_task_suspend(&mut state, &head(), &suspend, 2_000);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(state.tasks["t1"].attempt, Some(1));

    settle_promise(
        &mut state,
        "ext",
        "resolved",
        Value::default(),
        3_000,
        3_000,
    );
    assert_eq!(state.tasks["t1"].state, "pending");
    assert!(!state.tasks["t1"].attempt_ended);

    let body = acquire(&mut state, "t1", version, 4_000);
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(body["data"]["task"]["attempt"], 1);
}

#[test]
fn duplicate_acquire_does_not_advance_attempt() {
    let mut state = OriginState::new("origin-a");
    let version = create_task(&mut state, "t1", 1_000);
    release(&mut state, "t1", version, 1_500);

    let first = acquire(&mut state, "t1", version, 2_000);
    assert_eq!(first["head"]["status"], 200, "{first}");
    assert_eq!(first["data"]["task"]["attempt"], 2);

    let duplicate = acquire(&mut state, "t1", version, 2_001);
    assert_eq!(duplicate["head"]["status"], 409, "{duplicate}");
    assert_eq!(state.tasks["t1"].attempt, Some(2));

    let raw = task_create_raw("t1", 30_000);
    let data = decode_task_create(&raw, &head()).unwrap();
    let duplicate_create = handle_task_create(&mut state, &head(), &data, 2_002);
    let body: JsonValue = serde_json::from_slice(&duplicate_create).unwrap();
    assert_eq!(body["head"]["status"], 409, "{body}");
    assert_eq!(state.tasks["t1"].attempt, Some(2));
}

#[test]
fn halt_continue_keeps_same_attempt() {
    let mut state = OriginState::new("origin-a");
    let version = create_task(&mut state, "t1", 1_000);

    let halt = handle_task_halt(
        &mut state,
        &head(),
        &TaskHaltData {
            id: "t1".to_owned(),
        },
        2_000,
    );
    let body: JsonValue = serde_json::from_slice(&halt).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");

    let cont = handle_task_continue(
        &mut state,
        &head(),
        &TaskContinueData {
            id: "t1".to_owned(),
        },
        3_000,
    );
    let body: JsonValue = serde_json::from_slice(&cont).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");

    let body = acquire(&mut state, "t1", version, 4_000);
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(body["data"]["task"]["attempt"], 1);
}

#[test]
fn task_create_reacquire_after_release_starts_next_attempt() {
    let mut state = OriginState::new("origin-a");
    let version = create_task(&mut state, "t1", 1_000);
    release(&mut state, "t1", version, 2_000);

    let raw = task_create_raw("t1", 30_000);
    let data = decode_task_create(&raw, &head()).unwrap();
    let response = handle_task_create(&mut state, &head(), &data, 3_000);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(body["data"]["task"]["attempt"], 2);
}

#[test]
fn pre_change_task_record_starts_at_attempt_one_on_acquire() {
    let mut state = OriginState::new("origin-a");
    create_external(&mut state, "t1", 0);
    state.promises.get_mut("t1").unwrap().tags.insert(
        "workflow:target".to_owned(),
        "nats://workers/main".to_owned(),
    );
    state.tasks.insert(
        "t1".to_owned(),
        StoredTask {
            id: "t1".to_owned(),
            state: "pending".to_owned(),
            version: 0,
            resumes: Vec::new(),
            ttl: None,
            pid: None,
            timeout_at: Some(1_000),
            attempt: None,
            attempt_ended: false,
            attempt_count: None,
            policy_id: None,
            failure_class: None,
            next_retry_at: None,
            parked: None,
        },
    );

    let body = acquire(&mut state, "t1", 0, 2_000);
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(body["data"]["task"]["attempt"], 1);
}

#[test]
fn task_attempt_is_exposed_on_record_and_acquire_reply() {
    let mut state = OriginState::new("origin-a");
    let version = create_task(&mut state, "t1", 1_000);

    let record = serde_json::to_value(state.tasks["t1"].to_task()).unwrap();
    assert_eq!(record["attempt"], 1);
    let proto = serde_json::to_value(stored_task_to_proto(&state.tasks["t1"])).unwrap();
    assert!(proto["attempt"] == json!(1) || proto["attempt"] == json!("1"));

    release(&mut state, "t1", version, 2_000);
    let body = acquire(&mut state, "t1", version, 3_000);
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(body["data"]["task"]["attempt"], 2);
}

#[test]
fn task_created_already_fulfilled_has_no_attempt() {
    let mut state = OriginState::new("origin-a");
    let raw = task_create_raw("done", 0);
    let data = decode_task_create(&raw, &head()).unwrap();
    let response = handle_task_create(&mut state, &head(), &data, 1_000);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();

    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(state.tasks["done"].state, "fulfilled");
    assert_eq!(state.tasks["done"].attempt, None);
    assert!(body["data"]["task"].get("attempt").is_none());
}

#[test]
fn attempt_marker_is_durable_but_not_exposed_on_the_task_record() {
    let mut state = OriginState::new("origin-a");
    let version = create_task(&mut state, "t1", 1_000);
    release(&mut state, "t1", version, 2_000);

    let stored = serde_json::to_value(&state.tasks["t1"]).unwrap();
    assert_eq!(stored["attemptEnded"], true);
    let wire = serde_json::to_value(state.tasks["t1"].to_task()).unwrap();
    assert!(wire.get("attemptEnded").is_none());
}
