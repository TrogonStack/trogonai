//! Promise state-machine correctness tests.
//!
//! Covers the transition rows for:
//!   applyPromiseCreate, applyPromiseSettle, settlePromise, handlePromise*,
//!   handlePromiseRegisterCallback, handlePromiseRegisterListener, applyTimeouts.
//!
//! Every test drives the pure state-machine layer (no NATS).

use durable_nats::promises::{
    apply_promise_create, apply_promise_settle, apply_timeouts, handle_promise_create,
    handle_promise_register_callback, handle_promise_register_listener, handle_promise_settle,
    settle_promise,
};
use durable_nats::protocol::{
    PromiseCreateData, PromiseRegisterCallbackData, PromiseRegisterListenerData, PromiseSettleData,
    RequestHead, Tags, Value, VERSION,
};
use durable_nats::store::OriginState;
use serde_json::Value as JsonValue;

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

fn create_data(id: &str, timeout_at: i64) -> PromiseCreateData {
    PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(std::collections::HashMap::new()),
    }
}

fn create_data_with_target(id: &str, timeout_at: i64, target: &str) -> PromiseCreateData {
    let mut tags = std::collections::HashMap::new();
    tags.insert("workflow:target".to_owned(), target.to_owned());
    PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(tags),
    }
}

fn create_data_with_timer(id: &str, timeout_at: i64) -> PromiseCreateData {
    let mut tags = std::collections::HashMap::new();
    tags.insert("workflow:timer".to_owned(), "true".to_owned());
    PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(tags),
    }
}

fn parse_response(bytes: &[u8]) -> JsonValue {
    serde_json::from_slice(bytes).unwrap()
}

// ---- promise.create: pending path (rows 10/24/38/52) ----

#[test]
fn promise_create_pending_no_target_no_task_no_execute_message() {
    // Row 10: now < timeoutAt, no target → pending promise, no task, no execute msg.
    let mut state = fresh_state();
    let data = create_data("p1", 10_000);
    let (promise_id, task_id, created) = apply_promise_create(&mut state, &data, 1_000, 1_000);

    assert_eq!(promise_id, "p1");
    assert!(task_id.is_none(), "no task when no target");
    assert!(created, "must return created=true");
    assert_eq!(state.promises["p1"].state, "pending");
    assert!(!state.tasks.contains_key("p1"), "no task stored");
    // No execute message in outbox
    assert!(
        state
            .messages
            .iter()
            .all(|m| !m.key.starts_with("execute:")),
        "no execute message when no target"
    );
    // A promise timeout must be registered
    assert!(
        state
            .timeouts
            .iter()
            .any(|t| t.op == "publish" && t.subject.contains("promise")),
        "promise timeout must be registered"
    );
}

#[test]
fn promise_create_pending_with_target_creates_task_and_execute_message() {
    // Row 38: now < timeoutAt, target set → pending promise + pending task + execute msg.
    let mut state = fresh_state();
    let data = create_data_with_target("p2", 10_000, "nats://worker");
    let (promise_id, task_id, created) = apply_promise_create(&mut state, &data, 1_000, 1_000);

    assert_eq!(promise_id, "p2");
    assert!(task_id.is_some(), "task must be created");
    assert!(created);
    assert_eq!(state.promises["p2"].state, "pending");
    assert!(state.tasks.contains_key("p2"), "task must be stored");
    assert_eq!(state.tasks["p2"].state, "pending");

    // handle_promise_create emits the execute message
    let mut state2 = fresh_state();
    let data2 = create_data_with_target("p3", 10_000, "nats://worker");
    let head = make_head("c1");
    let resp = handle_promise_create(&mut state2, &head, &data2, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert!(
        state2.messages.iter().any(|m| m.key == "execute:p3"),
        "execute message must be in outbox after handle_promise_create"
    );
    // Task retry timeout must be registered
    assert!(
        state2
            .timeouts
            .iter()
            .any(|t| t.op == "publish" && t.subject.contains("task")),
        "task retry timeout must be registered"
    );
}

// ---- promise.create: immediately settled ----

#[test]
fn promise_create_expired_no_timer_becomes_rejected_timedout() {
    // Row 11/25/39/53: now >= timeoutAt, no timer → rejected_timedout.
    let mut state = fresh_state();
    let data = create_data("p4", 500); // timeout in the past
    let (promise_id, _, created) = apply_promise_create(&mut state, &data, 1_000, 1_000);

    assert_eq!(promise_id, "p4");
    assert!(created);
    assert_eq!(state.promises["p4"].state, "rejected_timedout");
    assert!(state.promises["p4"].settled_at.is_some());
    // createdAt should be min(now=1000, timeoutAt=500) = 500
    assert_eq!(
        state.promises["p4"].created_at, 500,
        "createdAt must be min(now, timeoutAt)"
    );
}

#[test]
fn promise_create_expired_with_timer_becomes_resolved() {
    // Row: now >= timeoutAt, timer=true → resolved.
    let mut state = fresh_state();
    let data = create_data_with_timer("p5", 500);
    let (promise_id, _, created) = apply_promise_create(&mut state, &data, 1_000, 1_000);

    assert_eq!(promise_id, "p5");
    assert!(created);
    assert_eq!(state.promises["p5"].state, "resolved");
}

// ---- promise.create: idempotent ----

#[test]
fn promise_create_idempotent_returns_existing_unchanged() {
    // If the promise already exists, return it unchanged (idempotent create).
    let mut state = fresh_state();
    let data = create_data("p6", 10_000);
    let (_, _, created1) = apply_promise_create(&mut state, &data, 1_000, 1_000);
    assert!(created1);

    let initial_state_str = state.promises["p6"].state.clone();
    let (_, _, created2) = apply_promise_create(&mut state, &data, 2_000, 2_000);
    assert!(!created2, "second create must return created=false");
    assert_eq!(
        state.promises["p6"].state, initial_state_str,
        "state must be unchanged"
    );
}

// ---- promise.settle: happy path ----

#[test]
fn promise_settle_transitions_pending_to_resolved() {
    let mut state = fresh_state();
    let data = create_data("p7", 10_000);
    apply_promise_create(&mut state, &data, 1_000, 1_000);

    let settle = PromiseSettleData {
        id: "p7".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let (status, pid) = apply_promise_settle(&mut state, &settle, 2_000);
    assert_eq!(status, 200);
    assert_eq!(pid, Some("p7".to_owned()));
    assert_eq!(state.promises["p7"].state, "resolved");
    assert_eq!(
        state.promises["p7"].settled_at,
        Some(2_000),
        "settledAt must be set to now"
    );
}

#[test]
fn promise_settle_idempotent_already_settled() {
    // Already settled → return 200 with the existing promise unchanged (idempotent settle).
    let mut state = fresh_state();
    let data = create_data("p8", 10_000);
    apply_promise_create(&mut state, &data, 1_000, 1_000);
    let settle = PromiseSettleData {
        id: "p8".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    apply_promise_settle(&mut state, &settle, 2_000);

    // Re-settle with a different state; must be idempotent
    let settle2 = PromiseSettleData {
        id: "p8".to_owned(),
        state: "rejected".to_owned(),
        value: Value::default(),
    };
    let (status, _) = apply_promise_settle(&mut state, &settle2, 3_000);
    assert_eq!(status, 200);
    assert_eq!(
        state.promises["p8"].state, "resolved",
        "state must not change on re-settle"
    );
}

#[test]
fn promise_settle_not_found_returns_404() {
    // Promise not found → 404.
    let mut state = fresh_state();
    let settle = PromiseSettleData {
        id: "does-not-exist".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let (status, pid) = apply_promise_settle(&mut state, &settle, 1_000);
    assert_eq!(status, 404);
    assert!(pid.is_none());
}

#[test]
fn promise_settle_cancels_promise_timeout() {
    // settle_promise calls purgePromiseTimeout → a "purge" entry in timeouts.
    let mut state = fresh_state();
    let data = create_data("p9", 10_000);
    apply_promise_create(&mut state, &data, 1_000, 1_000);
    // Clear timeouts to get a clean slate
    state.timeouts.clear();

    let settle = PromiseSettleData {
        id: "p9".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    apply_promise_settle(&mut state, &settle, 2_000);
    assert!(
        state
            .timeouts
            .iter()
            .any(|t| t.op == "purge" && t.subject.contains("promise")),
        "settling a promise must emit a purge timeout for the promise"
    );
}

// ---- settle_promise: EnqueueResume fires for awaiters (settle_promise callbacks loop) ----

#[test]
fn settle_promise_enqueues_resume_for_awaiter_and_wakes_suspended_task() {
    // For each awaiter registered in Callbacks[sp.ID], enqueue a resume and unblock the task.
    let mut state = fresh_state();
    // Create the awaited promise
    let awaited_data = create_data("awaited", 10_000);
    apply_promise_create(&mut state, &awaited_data, 1_000, 1_000);
    // Create the awaiter promise (with target so it gets a task)
    let awaiter_data = create_data_with_target("awaiter", 10_000, "nats://worker");
    apply_promise_create(&mut state, &awaiter_data, 1_000, 1_000);
    // Manually suspend the awaiter task
    state.tasks.get_mut("awaiter").unwrap().state = "suspended".to_owned();
    // Register callback
    state
        .callbacks
        .entry("awaited".to_owned())
        .or_default()
        .push("awaiter".to_owned());

    settle_promise(
        &mut state,
        "awaited",
        "resolved",
        Value::default(),
        2_000,
        2_000,
    );

    let task = &state.tasks["awaiter"];
    assert!(
        task.resumes.contains(&"awaited".to_owned()),
        "awaiter resumes must contain awaited id"
    );
    assert_eq!(
        task.state, "pending",
        "suspended task must transition to pending on resume"
    );
    assert!(
        state.messages.iter().any(|m| m.key == "execute:awaiter"),
        "execute message must be emitted for resumed task"
    );
    // callbacks cleared after settlement
    assert!(
        !state.callbacks.contains_key("awaited"),
        "callbacks must be cleared after settlement"
    );
}

// ---- settle_promise: Send(Unblock) for listeners (settle_promise listeners loop) ----

#[test]
fn settle_promise_sends_unblock_for_listeners() {
    // For each address in Listeners[sp.ID], upsert an unblock message in the outbox.
    let mut state = fresh_state();
    let data = create_data("listened", 10_000);
    apply_promise_create(&mut state, &data, 1_000, 1_000);
    state
        .listeners
        .entry("listened".to_owned())
        .or_default()
        .push("nats://listener-addr".to_owned());

    settle_promise(
        &mut state,
        "listened",
        "resolved",
        Value::default(),
        2_000,
        2_000,
    );

    assert!(
        state
            .messages
            .iter()
            .any(|m| m.key.starts_with("unblock:listened:")),
        "unblock message must be emitted for listener"
    );
    assert!(
        !state.listeners.contains_key("listened"),
        "listeners must be cleared after settlement"
    );
}

#[test]
fn settle_promise_listener_idempotent_upsert() {
    // Registering the same listener twice must yield only one outbox message (upsert).
    let mut state = fresh_state();
    let data = create_data("lp", 10_000);
    apply_promise_create(&mut state, &data, 1_000, 1_000);
    // Register the same address twice
    state
        .listeners
        .entry("lp".to_owned())
        .or_default()
        .push("nats://addr".to_owned());
    state
        .listeners
        .entry("lp".to_owned())
        .or_default()
        .push("nats://addr".to_owned());

    settle_promise(&mut state, "lp", "resolved", Value::default(), 2_000, 2_000);

    let unblock_count = state
        .messages
        .iter()
        .filter(|m| m.key == "unblock:lp:nats://addr")
        .count();
    assert_eq!(
        unblock_count, 1,
        "duplicate listener address must produce exactly one unblock message"
    );
}

// ---- handle_promise_register_callback ----

#[test]
fn register_callback_on_settled_awaited_resumes_awaiter_immediately() {
    // Rows 112-121: awaited already settled → fire EnqueueResume immediately.
    let mut state = fresh_state();
    // Create and settle the awaited promise. Tagged with a target so it is
    // external and eligible for register_callback.
    let awaited_data = create_data_with_target("awaited2", 10_000, "nats://worker-awaited");
    apply_promise_create(&mut state, &awaited_data, 1_000, 1_000);
    let settle = PromiseSettleData {
        id: "awaited2".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    apply_promise_settle(&mut state, &settle, 2_000);
    // Create awaiter with target
    let awaiter_data = create_data_with_target("awaiter2", 10_000, "nats://worker");
    apply_promise_create(&mut state, &awaiter_data, 1_000, 1_000);
    state.tasks.get_mut("awaiter2").unwrap().state = "suspended".to_owned();

    let head = make_head("c");
    let cb_data = PromiseRegisterCallbackData {
        awaiter: "awaiter2".to_owned(),
        awaited: "awaited2".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &head, &cb_data, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert!(
        state.tasks["awaiter2"]
            .resumes
            .contains(&"awaited2".to_owned()),
        "awaiter must have awaited in resumes"
    );
    assert_eq!(
        state.tasks["awaiter2"].state, "pending",
        "suspended awaiter must become pending"
    );
}

#[test]
fn register_callback_returns_422_when_awaiter_has_no_target() {
    // Awaiter without a target → 422.
    let mut state = fresh_state();
    let awaited_data = create_data("aw", 10_000);
    apply_promise_create(&mut state, &awaited_data, 1_000, 1_000);
    let awaiter_data = create_data("ar-no-target", 10_000); // no target tag
    apply_promise_create(&mut state, &awaiter_data, 1_000, 1_000);

    let head = make_head("c");
    let cb_data = PromiseRegisterCallbackData {
        awaiter: "ar-no-target".to_owned(),
        awaited: "aw".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &head, &cb_data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 422);
}

#[test]
fn register_callback_returns_422_when_awaiter_not_found() {
    // Awaiter promise not found → 422.
    let mut state = fresh_state();
    let awaited_data = create_data("aw2", 10_000);
    apply_promise_create(&mut state, &awaited_data, 1_000, 1_000);

    let head = make_head("c");
    let cb_data = PromiseRegisterCallbackData {
        awaiter: "non-existent-awaiter".to_owned(),
        awaited: "aw2".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &head, &cb_data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 422);
}

#[test]
fn register_callback_returns_404_when_awaited_not_found() {
    // Awaited promise not found → 404.
    let mut state = fresh_state();
    let awaiter_data = create_data_with_target("ar3", 10_000, "nats://w");
    apply_promise_create(&mut state, &awaiter_data, 1_000, 1_000);

    let head = make_head("c");
    let cb_data = PromiseRegisterCallbackData {
        awaiter: "ar3".to_owned(),
        awaited: "non-existent-awaited".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &head, &cb_data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 404);
}

// ---- handle_promise_register_listener ----

#[test]
fn register_listener_on_pending_promise_registers_and_returns_200() {
    // Rows 123-126: awaited pending → register listener.
    let mut state = fresh_state();
    let data = create_data_with_target("lp2", 10_000, "nats://w");
    apply_promise_create(&mut state, &data, 1_000, 1_000);

    let head = make_head("c");
    let rl_data = PromiseRegisterListenerData {
        awaited: "lp2".to_owned(),
        address: "nats://listener".to_owned(),
    };
    let resp = handle_promise_register_listener(&mut state, &head, &rl_data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert!(
        state
            .listeners
            .get("lp2")
            .map(|v| v.contains(&"nats://listener".to_owned()))
            .unwrap_or(false),
        "listener must be registered"
    );
}

#[test]
fn register_listener_on_settled_promise_returns_200_without_registering() {
    // Rows 127-130: awaited already settled → return promise, no registration.
    let mut state = fresh_state();
    let data = create_data_with_target("lp3", 10_000, "nats://w");
    apply_promise_create(&mut state, &data, 1_000, 1_000);
    let settle = PromiseSettleData {
        id: "lp3".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    apply_promise_settle(&mut state, &settle, 2_000);

    let head = make_head("c");
    let rl_data = PromiseRegisterListenerData {
        awaited: "lp3".to_owned(),
        address: "nats://listener".to_owned(),
    };
    let resp = handle_promise_register_listener(&mut state, &head, &rl_data, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert!(
        !state.listeners.contains_key("lp3"),
        "listener must NOT be registered on settled promise"
    );
}

#[test]
fn register_listener_on_non_external_awaited_returns_422() {
    let mut state = fresh_state();
    let data = create_data("lp4", 10_000);
    apply_promise_create(&mut state, &data, 1_000, 1_000);

    let head = make_head("c");
    let rl_data = PromiseRegisterListenerData {
        awaited: "lp4".to_owned(),
        address: "nats://listener".to_owned(),
    };
    let resp = handle_promise_register_listener(&mut state, &head, &rl_data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 422);
    assert_eq!(v["data"], "awaited promise is not external");
    assert!(!state.listeners.contains_key("lp4"));
}

#[test]
fn register_listener_not_found_returns_404() {
    let mut state = fresh_state();
    let head = make_head("c");
    let rl_data = PromiseRegisterListenerData {
        awaited: "missing".to_owned(),
        address: "nats://x".to_owned(),
    };
    let resp = handle_promise_register_listener(&mut state, &head, &rl_data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 404);
}

// ---- apply_timeouts ----

#[test]
fn apply_timeouts_expires_pending_promises_at_or_past_deadline() {
    // Skips non-pending promises and those whose timeout_at is still in the future.
    let mut state = fresh_state();
    // Promise whose timeout_at == now (should expire)
    let data1 = create_data("at1", 1_000);
    apply_promise_create(&mut state, &data1, 1_000, 1_000);
    // Force it back to pending (it might have been settled immediately)
    state.promises.get_mut("at1").unwrap().state = "pending".to_owned();

    // Promise that should NOT expire yet
    let data2 = create_data("at2", 99_999);
    apply_promise_create(&mut state, &data2, 1_000, 1_000);

    apply_timeouts(&mut state, 1_000);

    assert_eq!(state.promises["at1"].state, "rejected_timedout");
    assert_eq!(
        state.promises["at2"].state, "pending",
        "at2 must remain pending"
    );
}

#[test]
fn apply_timeouts_uses_timer_logic() {
    // Timer promises become "resolved" not "rejected_timedout".
    let mut state = fresh_state();
    let data = create_data_with_timer("timer1", 1_000);
    apply_promise_create(&mut state, &data, 1_000, 1_000);
    state.promises.get_mut("timer1").unwrap().state = "pending".to_owned();
    state.promises.get_mut("timer1").unwrap().timeout_at = 500;

    apply_timeouts(&mut state, 1_000);

    assert_eq!(state.promises["timer1"].state, "resolved");
}

#[test]
fn apply_timeouts_is_idempotent_for_already_settled_promises() {
    let mut state = fresh_state();
    let data = create_data("idem", 10_000);
    apply_promise_create(&mut state, &data, 1_000, 1_000);
    // Manually settle it
    state.promises.get_mut("idem").unwrap().state = "resolved".to_owned();
    state.promises.get_mut("idem").unwrap().timeout_at = 500;

    apply_timeouts(&mut state, 1_000);

    assert_eq!(
        state.promises["idem"].state, "resolved",
        "settled promise must not be re-settled"
    );
}

// ---- handle_promise_settle response shape ----

#[test]
fn handle_promise_settle_returns_404_for_missing_promise() {
    let mut state = fresh_state();
    let head = make_head("c");
    let data = PromiseSettleData {
        id: "missing".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let resp = handle_promise_settle(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 404);
}

#[test]
fn handle_promise_create_returns_200_and_promise() {
    let mut state = fresh_state();
    let head = make_head("c");
    let data = create_data("pr1", 10_000);
    let resp = handle_promise_create(&mut state, &head, &data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert_eq!(v["kind"], "promise.create");
    assert_eq!(v["data"]["promise"]["id"], "pr1");
    assert_eq!(v["data"]["promise"]["state"], "pending");
}
