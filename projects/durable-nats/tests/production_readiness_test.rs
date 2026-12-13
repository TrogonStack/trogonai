//! Regression tests for production-readiness fixes.
//!
//! These cases cover recovery and validation before mutation:
//! - promise.register_callback on a settled promise must fully wake a
//!   suspended awaiter (retry timeout + execute message), not just flip state.
//! - task.fulfill must not mutate the task before its action is validated.

use durable_nats::promises::{
    apply_promise_create, handle_promise_register_callback, settle_promise,
};
use durable_nats::protocol::{
    timestamp_ms_to_datetime, to_raw_value, PromiseCreateData, PromiseRegisterCallbackData,
    PromiseSettleData, RequestHead, ScheduleCreateData, Tags, TaskCreateData, TaskFulfillData,
    Value, MAX_TIMESTAMP_MS, TASK_RETRY_TTL, VERSION,
};
use durable_nats::schedules::{handle_schedule_create, handle_schedule_timeout};
use durable_nats::store::OriginState;
use durable_nats::tasks::handle_task_fulfill;
use serde_json::{json, value::RawValue, Value as JsonValue};
use validator::Validate;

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

fn create_promise(
    state: &mut OriginState,
    id: &str,
    target: Option<&str>,
    timeout_at: i64,
    now: i64,
) {
    let mut tags = std::collections::HashMap::new();
    if let Some(t) = target {
        tags.insert("workflow:target".to_owned(), t.to_owned());
    }
    let data = PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(tags),
    };
    apply_promise_create(state, &data, now, now);
}

#[test]
fn register_callback_on_settled_promise_fully_wakes_suspended_awaiter() {
    let mut state = OriginState::new("test-origin");
    let now = 1_000;

    // Awaiter: pending promise with target, whose task is suspended.
    create_promise(&mut state, "awaiter", Some("nats://worker"), 60_000, now);
    {
        let task = state.tasks.get_mut("awaiter").unwrap();
        task.state = "suspended".to_owned();
        task.ttl = None;
        task.pid = None;
        task.timeout_at = None;
    }

    // Awaited: created with a past timeout, so it is settled on creation.
    // Tagged with a target so it is external and eligible for register_callback.
    create_promise(&mut state, "awaited", Some("nats://worker-2"), 500, now);
    assert!(
        state.promises["awaited"].is_settled(),
        "precondition: awaited settled"
    );

    state.messages.clear();
    state.timeouts.clear();

    let data = PromiseRegisterCallbackData {
        awaiter: "awaiter".to_owned(),
        awaited: "awaited".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &make_head("rc1"), &data, now);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);

    let task = &state.tasks["awaiter"];
    assert_eq!(
        task.state, "pending",
        "suspended awaiter must transition to pending"
    );
    assert_eq!(task.resumes, vec!["awaited".to_owned()]);
    assert_eq!(
        task.timeout_at,
        Some(now + TASK_RETRY_TTL),
        "woken task must carry a retry deadline or it can never be retried"
    );
    assert!(
        state.messages.iter().any(|m| m.key == "execute:awaiter"),
        "an execute message must be enqueued so a worker actually picks the task up"
    );
    assert!(
        state
            .timeouts
            .iter()
            .any(|t| t.op == "publish" && t.subject.contains("task")),
        "a retry timeout must be scheduled for the woken task"
    );
}

#[test]
fn register_callback_on_settled_promise_with_non_suspended_awaiter_only_records_resume() {
    let mut state = OriginState::new("test-origin");
    let now = 1_000;

    create_promise(&mut state, "awaiter", Some("nats://worker"), 60_000, now);
    assert_eq!(state.tasks["awaiter"].state, "pending");
    // Tagged with a target so it is external and eligible for register_callback.
    create_promise(&mut state, "awaited", Some("nats://worker-2"), 500, now);

    state.messages.clear();
    state.timeouts.clear();

    let data = PromiseRegisterCallbackData {
        awaiter: "awaiter".to_owned(),
        awaited: "awaited".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &make_head("rc2"), &data, now);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);

    let task = &state.tasks["awaiter"];
    assert_eq!(
        task.state, "pending",
        "non-suspended awaiter state is untouched"
    );
    assert_eq!(task.resumes, vec!["awaited".to_owned()]);
    assert!(
        state.messages.is_empty(),
        "no execute message for a task that was not suspended"
    );
}

#[test]
fn task_fulfill_with_unparsed_action_leaves_task_acquired() {
    let mut state = OriginState::new("test-origin");
    let now = 1_000;

    create_promise(&mut state, "t1", Some("nats://worker"), 60_000, now);
    {
        let task = state.tasks.get_mut("t1").unwrap();
        task.state = "acquired".to_owned();
        task.version = 1;
        task.ttl = Some(5_000);
        task.pid = Some("pid1".to_owned());
        task.timeout_at = Some(now + 5_000);
    }

    let data = TaskFulfillData {
        id: "t1".to_owned(),
        version: Some(1),
        action: RawValue::from_string(json!({}).to_string()).unwrap(),
        parsed_action: None,
    };
    let resp = handle_task_fulfill(&mut state, &make_head("f1"), &data, now);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 400);

    let task = &state.tasks["t1"];
    assert_eq!(
        task.state, "acquired",
        "a rejected fulfill must not transition the task"
    );
    assert_eq!(task.version, 1);
    assert_eq!(task.ttl, Some(5_000));
    assert_eq!(task.pid.as_deref(), Some("pid1"));
    assert_eq!(task.timeout_at, Some(now + 5_000));
    assert!(
        state.promises["t1"].is_pending(),
        "promise must remain pending after a rejected fulfill"
    );
}

#[test]
fn duplicate_callback_registration_produces_single_resume() {
    let mut state = OriginState::new("test-origin");
    let now = 1_000;

    create_promise(&mut state, "awaiter", Some("nats://worker"), 60_000, now);
    create_promise(&mut state, "awaited", Some("nats://worker"), 60_000, now);

    let data = PromiseRegisterCallbackData {
        awaiter: "awaiter".to_owned(),
        awaited: "awaited".to_owned(),
    };
    handle_promise_register_callback(&mut state, &make_head("d1"), &data, now);
    handle_promise_register_callback(&mut state, &make_head("d2"), &data, now);
    assert_eq!(
        state.callbacks["awaited"],
        vec!["awaiter".to_owned()],
        "re-registering the same callback must not duplicate the awaiter"
    );

    settle_promise(
        &mut state,
        "awaited",
        "resolved",
        Value::default(),
        now + 10,
        now + 10,
    );
    assert_eq!(
        state.tasks["awaiter"].resumes,
        vec!["awaited".to_owned()],
        "settlement must record exactly one resume per awaited promise"
    );
}

#[test]
fn ttl_and_timeout_validators_reject_out_of_range_values() {
    let create = TaskCreateData {
        pid: "p1".to_owned(),
        ttl: 32_000_000_000_000,
        action: RawValue::from_string(json!({}).to_string()).unwrap(),
        parsed_action: None,
    };
    assert!(
        create.validate().is_err(),
        "ttl beyond one year must fail validation"
    );

    let promise = PromiseCreateData {
        id: "p".to_owned(),
        timeout_at: Some(i64::MAX),
        param: Value::default(),
        tags: Tags::default(),
    };
    assert!(
        promise.validate().is_ok(),
        "i64::MAX is the clients' never-times-out sentinel and must be accepted"
    );

    let schedule = ScheduleCreateData {
        id: "s".to_owned(),
        cron: "* * * * *".to_owned(),
        promise_id: "sp".to_owned(),
        promise_timeout: Some(i64::MAX),
        promise_param: Value::default(),
        promise_tags: Tags::default(),
    };
    assert!(
        schedule.validate().is_ok(),
        "unbounded promise_timeout must be accepted; the firing path clamps it"
    );
}

#[test]
fn promise_create_with_forever_sentinel_clamps_instead_of_rejecting() {
    let mut state = OriginState::new("test-origin");
    let data = PromiseCreateData {
        id: "forever".to_owned(),
        timeout_at: Some(i64::MAX),
        param: Value::default(),
        tags: Tags::default(),
    };
    apply_promise_create(&mut state, &data, 1_000, 1_000);
    let sp = &state.promises["forever"];
    assert_eq!(sp.state, "pending");
    assert_eq!(
        sp.timeout_at, MAX_TIMESTAMP_MS,
        "stored timeout must clamp to the timestamp ceiling"
    );
}

#[test]
fn timestamp_conversion_clamps_instead_of_substituting_wall_clock() {
    assert_eq!(
        timestamp_ms_to_datetime(i64::MAX).timestamp_millis(),
        MAX_TIMESTAMP_MS,
        "out-of-range timestamps must clamp to the ceiling, not silently become now"
    );
    assert_eq!(timestamp_ms_to_datetime(i64::MIN).timestamp_millis(), 0);
    assert_eq!(
        timestamp_ms_to_datetime(1_700_000_000_000).timestamp_millis(),
        1_700_000_000_000
    );
}

#[test]
fn to_raw_value_round_trips_and_response_is_never_empty() {
    let raw = to_raw_value(&json!({"a": 1})).expect("serializable value");
    assert_eq!(raw.get(), r#"{"a":1}"#);

    let resp = durable_nats::protocol::response("promise.get", "c1", 200, json!({"promise": null}));
    assert!(!resp.is_empty(), "response bytes must never be empty");
    let v: JsonValue = serde_json::from_slice(&resp).unwrap();
    assert_eq!(v["head"]["status"], 200);
}

#[test]
fn schedule_create_rejects_cron_with_no_future_occurrence() {
    let mut state = OriginState::new("test-origin");
    let data = ScheduleCreateData {
        id: "never".to_owned(),
        cron: "0 0 30 2 *".to_owned(),
        promise_id: "sp-{{.timestamp}}".to_owned(),
        promise_timeout: Some(60_000),
        promise_param: Value::default(),
        promise_tags: Tags::default(),
    };
    let resp = handle_schedule_create(&mut state, &make_head("sc1"), &data, 1_700_000_000_000);
    let v = parse_response(&resp);
    assert_eq!(
        v["head"]["status"], 400,
        "a cron that can never fire must be rejected, not stored with next_run_at=now"
    );
    assert!(
        !state.schedules.contains_key("never"),
        "rejected schedule must not be stored"
    );
}

#[test]
fn schedule_timeout_clamps_promise_timeout_overflow() {
    let mut state = OriginState::new("test-origin");
    let now = 1_700_000_000_000;
    let data = ScheduleCreateData {
        id: "s1".to_owned(),
        cron: "* * * * *".to_owned(),
        promise_id: "sp-{{.timestamp}}".to_owned(),
        promise_timeout: Some(MAX_TIMESTAMP_MS),
        promise_param: Value::default(),
        promise_tags: Tags::default(),
    };
    let resp = handle_schedule_create(&mut state, &make_head("sc2"), &data, now);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);

    let fired_next = state.schedules["s1"].next_run_at;
    let token = state.schedules["s1"].token.clone();
    let timeout_data = durable_nats::protocol::ScheduleTimeoutData {
        id: "s1".to_owned(),
        token,
    };
    handle_schedule_timeout(&mut state, &make_head("st1"), &timeout_data, fired_next);

    let msg = state
        .messages
        .iter()
        .find(|m| m.key.starts_with("schedule.timeout:s1:"))
        .expect("schedule firing must enqueue a promise.create message");
    let body: JsonValue = serde_json::from_str(msg.message.get()).unwrap();
    let timeout_at = body["data"]["timeoutAt"].as_i64().unwrap();
    assert_eq!(
        timeout_at, MAX_TIMESTAMP_MS,
        "fired_at + promise_timeout must saturate at the timestamp ceiling, not wrap negative"
    );
}

#[test]
fn settle_promise_state_from_settle_data_still_validates() {
    let data = PromiseSettleData {
        id: "p".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    assert!(data.validate().is_ok());
}
