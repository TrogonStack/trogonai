//! Run-wide application retry accounting: charge decisions, scheduling,
//! compatibility and exposure over both transports.

use durable_nats::connectrpc::stored_task_to_proto;
use durable_nats::engine::{EngineInfo, ENGINE_CAPABILITIES, TASK_RETRY_ACCOUNTING_CAPABILITY};
use durable_nats::handler::{decode_task_create, decode_task_fulfill, dispatch};
use durable_nats::promises::{apply_promise_create, settle_promise};
use durable_nats::protocol::{
    schedule_at, HeartbeatItem, PromiseCreateData, RawRequest, RequestHead, RetryFailureClass,
    RetryPolicyId, Tags, TaskAcquireData, TaskContinueData, TaskHaltData, TaskHeartbeatData,
    TaskReleaseData, TaskRetryDecision, TaskTimeoutData, Value, RETRY_POLICY_MISMATCH_CODE,
    TASK_TIMEOUT_TYPE_LEASE, VERSION,
};
use durable_nats::store::OriginState;
use durable_nats::tasks::{
    handle_task_acquire, handle_task_continue, handle_task_create, handle_task_fulfill,
    handle_task_halt, handle_task_heartbeat, handle_task_release, handle_task_suspend,
    handle_task_timeout,
};
use serde_json::{json, value::RawValue, Value as JsonValue};

const ORIGIN: &str = "origin-a";

fn head() -> RequestHead {
    RequestHead {
        corr_id: "retry-test".to_owned(),
        version: VERSION.to_owned(),
        origin: ORIGIN.to_owned(),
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
    state.messages.clear();
    state.timeouts.clear();
    state.tasks[id].version
}

fn decision(policy: &str, class: RetryFailureClass, retry_after: i64) -> TaskRetryDecision {
    TaskRetryDecision {
        policy_id: RetryPolicyId::new(policy).unwrap(),
        failure_class: class,
        retry_after,
    }
}

fn release(
    state: &mut OriginState,
    id: &str,
    version: i32,
    now: i64,
    retry: Option<TaskRetryDecision>,
) -> JsonValue {
    let data = TaskReleaseData {
        id: id.to_owned(),
        version: Some(version),
        retry,
    };
    let response = handle_task_release(state, &head(), &data, now);
    serde_json::from_slice(&response).unwrap()
}

fn acquire(state: &mut OriginState, id: &str, version: i32, pid: &str, now: i64) -> JsonValue {
    let data = TaskAcquireData {
        id: id.to_owned(),
        version: Some(version),
        pid: pid.to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let response = handle_task_acquire(state, &head(), &data, now);
    serde_json::from_slice(&response).unwrap()
}

fn envelope(task: &durable_nats::store::StoredTask) -> JsonValue {
    json!({
        "attemptCount": task.attempt_count,
        "policyId": task.policy_id,
        "failureClass": task.failure_class,
        "nextRetryAt": task.next_retry_at,
    })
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

fn dispatch_json(state: &mut OriginState, kind: &str, data: JsonValue, now: i64) -> JsonValue {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: head(),
        data: RawValue::from_string(data.to_string()).unwrap(),
    };
    serde_json::from_slice(&dispatch(state, &req, None, None, now, false).unwrap()).unwrap()
}

#[test]
fn retry_release_charges_one_and_writes_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);

    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 5_000)),
    );

    assert_eq!(body["head"]["status"], 200, "{body}");
    let task = &state.tasks["t1"];
    assert_eq!(task.state, "pending");
    assert_eq!(
        task.attempt,
        Some(1),
        "the task attempt counter is separate"
    );
    assert_eq!(task.attempt_count, Some(1));
    assert_eq!(task.policy_id.as_ref().unwrap().as_str(), "policy-a");
    assert_eq!(task.failure_class, Some(RetryFailureClass::Business));
    assert_eq!(task.next_retry_at, Some(7_000));
    assert_eq!(task.timeout_at, Some(7_000));
    assert!(
        !state.messages.iter().any(|m| m.key == "execute:t1"),
        "the next execute intent must wait for nextRetryAt"
    );
    assert_eq!(state.timeouts.len(), 1);
    assert_eq!(state.timeouts[0].schedule_at, schedule_at(7_000));
}

#[test]
fn retry_release_increments_retained_count_for_same_policy() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);

    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(state.tasks["t1"].attempt_count, Some(1));

    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    assert_eq!(acquired["data"]["task"]["attemptCount"], 1);

    let body = release(
        &mut state,
        "t1",
        version,
        4_000,
        Some(decision("policy-a", RetryFailureClass::Timeout, 0)),
    );
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(state.tasks["t1"].attempt_count, Some(2));
    assert_eq!(
        state.tasks["t1"].failure_class,
        Some(RetryFailureClass::Timeout)
    );
    assert_eq!(state.tasks["t1"].next_retry_at, Some(4_000));
}

#[test]
fn retry_release_policy_mismatch_is_typed_and_leaves_task_untouched() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(body["head"]["status"], 200, "{body}");
    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let before = serde_json::to_value(&state.tasks["t1"]).unwrap();

    let body = release(
        &mut state,
        "t1",
        version,
        4_000,
        Some(decision("policy-b", RetryFailureClass::Business, 0)),
    );

    assert_eq!(body["head"]["status"], 409, "{body}");
    assert_eq!(body["data"]["code"], RETRY_POLICY_MISMATCH_CODE);
    assert_eq!(body["data"]["expectedPolicyId"], "policy-a");
    assert_eq!(body["data"]["providedPolicyId"], "policy-b");
    let after = serde_json::to_value(&state.tasks["t1"]).unwrap();
    assert_eq!(after, before, "a rejected decision must not write anything");
}

#[test]
fn retry_release_requires_the_acquisition_version() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);

    let body = release(
        &mut state,
        "t1",
        version + 1,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );

    assert_eq!(body["head"]["status"], 409, "{body}");
    assert!(envelope(&state.tasks["t1"])
        .as_object()
        .unwrap()
        .values()
        .all(|v| v.is_null()));
    assert_eq!(state.tasks["t1"].state, "acquired");
}

#[test]
fn pre_change_task_release_and_acquire_do_not_invent_an_envelope() {
    let mut state: OriginState = serde_json::from_value(json!({
        "origin": ORIGIN,
        "promises": {
            "t1": {
                "id": "t1",
                "state": "pending",
                "param": {},
                "value": {},
                "tags": {"workflow:target": "nats://workers/main"},
                "timeoutAt": 30_000,
                "createdAt": 1
            }
        },
        "tasks": {
            "t1": {
                "id": "t1",
                "state": "acquired",
                "version": 3,
                "resumes": [],
                "ttl": 5_000,
                "pid": "worker-old",
                "timeoutAt": 9_000
            }
        }
    }))
    .unwrap();

    let body = release(&mut state, "t1", 3, 2_000, None);
    assert_eq!(body["head"]["status"], 200, "{body}");
    let wire = serde_json::to_value(state.tasks["t1"].to_task()).unwrap();
    for field in ["attemptCount", "policyId", "failureClass", "nextRetryAt"] {
        assert!(wire.get(field).is_none(), "{field} must be absent: {wire}");
    }

    let acquired = acquire(&mut state, "t1", 3, "worker-new", 3_000);
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    assert_eq!(acquired["data"]["task"]["attempt"], 1);
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    for field in ["attemptCount", "policyId", "failureClass", "nextRetryAt"] {
        assert!(acquired["data"]["task"].get(field).is_none());
    }

    let action = json!({
        "kind": "promise.settle",
        "head": {"corrId": "settle", "version": VERSION},
        "data": {"id": "t1", "state": "resolved", "value": {}}
    });
    let raw = RawValue::from_string(
        json!({"id": "t1", "version": version, "action": action}).to_string(),
    )
    .unwrap();
    let data = decode_task_fulfill(&raw, &head()).unwrap();
    let response = handle_task_fulfill(&mut state, &head(), &data, 4_000);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(state.tasks["t1"].state, "fulfilled");
    let wire = serde_json::to_value(state.tasks["t1"].to_task()).unwrap();
    for field in ["attemptCount", "policyId", "failureClass", "nextRetryAt"] {
        assert!(wire.get(field).is_none(), "{field} must be absent: {wire}");
    }
}

#[test]
fn plain_release_leaves_retry_envelope_absent() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);

    let body = release(&mut state, "t1", version, 2_000, None);

    assert_eq!(body["head"]["status"], 200, "{body}");
    let wire = serde_json::to_value(state.tasks["t1"].to_task()).unwrap();
    for field in ["attemptCount", "policyId", "failureClass", "nextRetryAt"] {
        assert!(wire.get(field).is_none(), "{field} must be absent: {wire}");
    }
    assert!(state.messages.iter().any(|m| m.key == "execute:t1"));
}

#[test]
fn lease_expiry_preserves_retry_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(body["head"]["status"], 200, "{body}");
    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let before = envelope(&state.tasks["t1"]);
    let timeout_at = state.tasks["t1"].timeout_at.unwrap();

    handle_task_timeout(
        &mut state,
        &head(),
        &TaskTimeoutData {
            id: "t1".to_owned(),
            version,
            timeout_type: TASK_TIMEOUT_TYPE_LEASE,
            timeout_at,
        },
        timeout_at,
    );

    assert_eq!(state.tasks["t1"].state, "pending");
    assert_eq!(envelope(&state.tasks["t1"]), before);
}

#[test]
fn heartbeat_preserves_retry_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(body["head"]["status"], 200, "{body}");
    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let before = envelope(&state.tasks["t1"]);

    let response = handle_task_heartbeat(
        &mut state,
        &head(),
        &TaskHeartbeatData {
            pid: "worker-2".to_owned(),
            tasks: vec![HeartbeatItem {
                id: "t1".to_owned(),
                version,
            }],
        },
        4_000,
    );

    let body: JsonValue = serde_json::from_slice(&response).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(envelope(&state.tasks["t1"]), before);
}

#[test]
fn suspend_and_resume_preserve_retry_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(body["head"]["status"], 200, "{body}");
    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    create_external(&mut state, "ext", 3_000);
    let before = envelope(&state.tasks["t1"]);

    let suspend = durable_nats::protocol::TaskSuspendData {
        id: "t1".to_owned(),
        version: Some(version),
        actions: Vec::new(),
        parsed_actions: vec![durable_nats::protocol::PromiseRegisterCallbackData {
            awaiter: "t1".to_owned(),
            awaited: "ext".to_owned(),
        }],
    };
    let response = handle_task_suspend(&mut state, &head(), &suspend, 4_000);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(envelope(&state.tasks["t1"]), before);

    settle_promise(
        &mut state,
        "ext",
        "resolved",
        Value::default(),
        5_000,
        5_000,
    );
    assert_eq!(envelope(&state.tasks["t1"]), before);

    let acquired = acquire(&mut state, "t1", version, "worker-3", 6_000);
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    assert_eq!(acquired["data"]["task"]["attemptCount"], 1);
    assert_eq!(envelope(&state.tasks["t1"]), before);
}

#[test]
fn transport_redelivery_does_not_charge_twice() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let first = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(first["head"]["status"], 200, "{first}");

    let duplicate = release(
        &mut state,
        "t1",
        version,
        2_001,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(duplicate["head"]["status"], 409, "{duplicate}");
    assert_eq!(state.tasks["t1"].attempt_count, Some(1));

    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let duplicate_acquire = acquire(&mut state, "t1", version - 1, "worker-2", 3_001);
    assert_eq!(
        duplicate_acquire["head"]["status"], 409,
        "{duplicate_acquire}"
    );
    assert_eq!(state.tasks["t1"].attempt_count, Some(1));
}

#[test]
fn retry_not_due_task_is_not_offered_until_the_engine_clock_reaches_it() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 5_000)),
    );
    assert_eq!(body["head"]["status"], 200, "{body}");
    assert!(
        !state.messages.iter().any(|m| m.key == "execute:t1"),
        "a future retry must not queue an execute intent"
    );

    let early = acquire(&mut state, "t1", version, "worker-2", 6_999);
    assert_eq!(early["head"]["status"], 409, "{early}");

    let raw = task_create_raw("t1", 30_000);
    let data = decode_task_create(&raw, &head()).unwrap();
    let early_create = handle_task_create(&mut state, &head(), &data, 6_999);
    let early_create: JsonValue = serde_json::from_slice(&early_create).unwrap();
    assert_eq!(early_create["head"]["status"], 409, "{early_create}");
    assert_eq!(state.tasks["t1"].attempt_count, Some(1));

    handle_task_timeout(
        &mut state,
        &head(),
        &TaskTimeoutData {
            id: "t1".to_owned(),
            version,
            timeout_type: durable_nats::protocol::TASK_TIMEOUT_TYPE_RETRY,
            timeout_at: 7_000,
        },
        7_000,
    );
    assert!(state.messages.iter().any(|m| m.key == "execute:t1"));

    let due = acquire(&mut state, "t1", version, "worker-2", 7_000);
    assert_eq!(due["head"]["status"], 200, "{due}");
    assert_eq!(due["data"]["task"]["attemptCount"], 1);
    assert_eq!(due["data"]["task"]["nextRetryAt"], 7_000);
}

#[test]
fn retry_schedule_uses_engine_now_plus_the_worker_delay() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);

    let body = release(
        &mut state,
        "t1",
        version,
        10_000,
        Some(decision("policy-a", RetryFailureClass::Business, 5_000)),
    );

    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(state.tasks["t1"].next_retry_at, Some(15_000));
}

#[test]
fn retry_envelope_is_exposed_on_record_and_acquire_reply_over_both_transports() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Infrastructure, 0)),
    );
    assert_eq!(body["head"]["status"], 200, "{body}");

    let record = serde_json::to_value(state.tasks["t1"].to_task()).unwrap();
    assert_eq!(record["attemptCount"], 1);
    assert_eq!(record["policyId"], "policy-a");
    assert_eq!(record["failureClass"], "infrastructure");
    assert_eq!(record["nextRetryAt"], 2_000);

    let proto = stored_task_to_proto(&state.tasks["t1"]);
    assert_eq!(proto.attempt_count, Some(1));
    assert_eq!(proto.policy_id.as_deref(), Some("policy-a"));
    assert_eq!(proto.failure_class.as_deref(), Some("infrastructure"));
    assert_eq!(proto.next_retry_at, Some(2_000));

    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    assert_eq!(acquired["data"]["task"]["attemptCount"], 1);
    assert_eq!(acquired["data"]["task"]["policyId"], "policy-a");
    assert_eq!(acquired["data"]["task"]["failureClass"], "infrastructure");
    assert_eq!(acquired["data"]["task"]["nextRetryAt"], 2_000);

    let stored: durable_nats::store::StoredTask =
        serde_json::from_value(acquired["data"]["task"].clone()).unwrap();
    let proto = stored_task_to_proto(&stored);
    assert_eq!(proto.attempt_count, Some(1));
    assert_eq!(proto.policy_id.as_deref(), Some("policy-a"));
    assert_eq!(proto.failure_class.as_deref(), Some("infrastructure"));
    assert_eq!(proto.next_retry_at, Some(2_000));
}

#[test]
fn retry_release_commits_envelope_release_and_execute_intent_together() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);

    let body = dispatch_json(
        &mut state,
        "task.release",
        json!({
            "id": "t1",
            "version": version,
            "retry": {
                "policyId": "policy-a",
                "failureClass": "business",
                "retryAfter": 0
            }
        }),
        2_000,
    );

    assert_eq!(body["head"]["status"], 200, "{body}");
    let task = &state.tasks["t1"];
    assert_eq!(task.state, "pending");
    assert_eq!(task.attempt_count, Some(1));
    assert_eq!(task.policy_id.as_ref().unwrap().as_str(), "policy-a");
    assert_eq!(task.failure_class, Some(RetryFailureClass::Business));
    assert_eq!(task.next_retry_at, Some(2_000));
    assert!(state.messages.iter().any(|m| m.key == "execute:t1"));
    assert!(state.timeouts.iter().any(|t| t.op == "publish"));
}

#[test]
fn every_failure_class_can_be_retained() {
    for class in [
        RetryFailureClass::Business,
        RetryFailureClass::Infrastructure,
        RetryFailureClass::LeaseLoss,
        RetryFailureClass::Cancellation,
        RetryFailureClass::Timeout,
        RetryFailureClass::UnknownProviderOutcome,
    ] {
        let mut state = OriginState::new(ORIGIN);
        let version = create_task(&mut state, "t1", 1_000);
        let body = release(
            &mut state,
            "t1",
            version,
            2_000,
            Some(decision("p", class, 0)),
        );
        assert_eq!(body["head"]["status"], 200, "{class:?}: {body}");
        assert_eq!(state.tasks["t1"].failure_class, Some(class));
        let wire = serde_json::to_value(state.tasks["t1"].to_task()).unwrap();
        assert_eq!(wire["failureClass"], class.as_str());
    }
}

#[test]
fn retry_decision_rejects_malformed_wire_input() {
    let cases = [
        json!({"policyId": "", "failureClass": "business", "retryAfter": 0}),
        json!({"policyId": "p", "failureClass": "made_up", "retryAfter": 0}),
        json!({"policyId": "p", "failureClass": "business", "retryAfter": -1}),
        json!({"policyId": "p", "failureClass": "business", "retryAfter": "1"}),
        json!({"policyId": "p", "failureClass": "business"}),
        json!({"policyId": "p".repeat(257), "failureClass": "business", "retryAfter": 0}),
    ];
    for retry in cases {
        let mut state = OriginState::new(ORIGIN);
        let body = dispatch_json(
            &mut state,
            "task.release",
            json!({"id": "t1", "version": 1, "retry": retry}),
            2_000,
        );
        assert_eq!(body["head"]["status"], 400, "{retry}: {body}");
    }
}

#[test]
fn retry_count_saturates_instead_of_overflowing() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    state.tasks.get_mut("t1").unwrap().attempt_count = Some(u64::MAX);

    let body = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );

    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(state.tasks["t1"].attempt_count, Some(u64::MAX));
}

#[test]
fn engine_capabilities_include_retry_accounting() {
    assert!(ENGINE_CAPABILITIES.contains(&TASK_RETRY_ACCOUNTING_CAPABILITY));
    assert!(EngineInfo::current()
        .capabilities
        .contains(&TASK_RETRY_ACCOUNTING_CAPABILITY.to_owned()));
}

#[test]
fn plain_release_preserves_an_existing_retry_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let charged = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(charged["head"]["status"], 200, "{charged}");
    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let before = envelope(&state.tasks["t1"]);

    let body = release(&mut state, "t1", version, 4_000, None);

    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(envelope(&state.tasks["t1"]), before);
}

#[test]
fn acquisition_does_not_charge_retry_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let charged = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(charged["head"]["status"], 200, "{charged}");
    let before = envelope(&state.tasks["t1"]);

    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);

    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    assert_eq!(envelope(&state.tasks["t1"]), before);
}

#[test]
fn task_create_reacquire_does_not_charge_retry_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let charged = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(charged["head"]["status"], 200, "{charged}");
    let before = envelope(&state.tasks["t1"]);

    let raw = task_create_raw("t1", 30_000);
    let data = decode_task_create(&raw, &head()).unwrap();
    let response = handle_task_create(&mut state, &head(), &data, 3_000);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();

    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(body["data"]["task"]["attemptCount"], 1);
    assert_eq!(envelope(&state.tasks["t1"]), before);
}

#[test]
fn halt_and_continue_preserve_retry_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let charged = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(charged["head"]["status"], 200, "{charged}");
    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let before = envelope(&state.tasks["t1"]);

    let halted = handle_task_halt(
        &mut state,
        &head(),
        &TaskHaltData {
            id: "t1".to_owned(),
        },
        4_000,
    );
    let halted: JsonValue = serde_json::from_slice(&halted).unwrap();
    assert_eq!(halted["head"]["status"], 200, "{halted}");
    assert_eq!(envelope(&state.tasks["t1"]), before);

    let continued = handle_task_continue(
        &mut state,
        &head(),
        &TaskContinueData {
            id: "t1".to_owned(),
        },
        5_000,
    );
    let continued: JsonValue = serde_json::from_slice(&continued).unwrap();
    assert_eq!(continued["head"]["status"], 200, "{continued}");
    assert_eq!(envelope(&state.tasks["t1"]), before);

    let reacquired = acquire(&mut state, "t1", version, "worker-3", 6_000);
    assert_eq!(reacquired["head"]["status"], 200, "{reacquired}");
    assert_eq!(envelope(&state.tasks["t1"]), before);
}

#[test]
fn retry_accounting_never_settles_the_promise() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);

    let mut version = version;
    for (now, expected) in [(2_000, 1), (4_000, 2), (6_000, 3)] {
        let body = release(
            &mut state,
            "t1",
            version,
            now,
            Some(decision("policy-a", RetryFailureClass::Business, 0)),
        );
        assert_eq!(body["head"]["status"], 200, "{body}");
        assert_eq!(state.tasks["t1"].attempt_count, Some(expected));
        assert_eq!(state.promises["t1"].state, "pending");
        assert_eq!(state.promises["t1"].settlement_seq, None);
        let acquired = acquire(&mut state, "t1", version, "worker-2", now + 500);
        assert_eq!(acquired["head"]["status"], 200, "{acquired}");
        version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    }
}

#[test]
fn fulfillment_does_not_charge_or_clear_the_retry_envelope() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "t1", 1_000);
    let charged = release(
        &mut state,
        "t1",
        version,
        2_000,
        Some(decision("policy-a", RetryFailureClass::Business, 0)),
    );
    assert_eq!(charged["head"]["status"], 200, "{charged}");
    let acquired = acquire(&mut state, "t1", version, "worker-2", 3_000);
    let version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let before = envelope(&state.tasks["t1"]);

    let action = json!({
        "kind": "promise.settle",
        "head": {"corrId": "settle", "version": VERSION},
        "data": {"id": "t1", "state": "resolved", "value": {}}
    });
    let raw = RawValue::from_string(
        json!({"id": "t1", "version": version, "action": action}).to_string(),
    )
    .unwrap();
    let data = decode_task_fulfill(&raw, &head()).unwrap();
    let response = handle_task_fulfill(&mut state, &head(), &data, 4_000);
    let body: JsonValue = serde_json::from_slice(&response).unwrap();

    assert_eq!(body["head"]["status"], 200, "{body}");
    assert_eq!(state.tasks["t1"].state, "fulfilled");
    assert_eq!(state.promises["t1"].state, "resolved");
    assert_eq!(envelope(&state.tasks["t1"]), before);
}
