//! Offline unit tests for Lean promise-guard gaps (P-02 through P-05).
//!
//! No NATS server or Docker is required. Every test drives the pure
//! state-machine layer directly.

use std::collections::HashMap;

use durable_nats::handler::dispatch;
use durable_nats::promises::{
    apply_promise_create, apply_promise_settle, handle_promise_register_callback,
};
use durable_nats::protocol::{
    PromiseCreateData, PromiseRegisterCallbackData, PromiseSettleData, RawRequest, RequestHead,
    Tags, Value, VERSION,
};
use durable_nats::store::OriginState;
use serde_json::{json, Value as JsonValue};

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

fn external_tags() -> HashMap<String, String> {
    let mut tags = HashMap::new();
    tags.insert("workflow:external".to_owned(), "true".to_owned());
    tags
}

fn create_data(id: &str, timeout_at: i64, tags: HashMap<String, String>) -> PromiseCreateData {
    PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(tags),
    }
}

fn dispatch_json(state: &mut OriginState, kind: &str, data: JsonValue) -> JsonValue {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: make_head("c1"),
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    };
    let resp = dispatch(state, &req, None, None, 1_000, false).unwrap();
    parse_response(&resp)
}

fn has_execute_msg(state: &OriginState, task_id: &str) -> bool {
    let key = format!("execute:{task_id}");
    state.messages.iter().any(|m| m.key == key)
}

// ---- P-02.g3c: expired create with target yields fulfilled task, no dispatch ----

#[test]
fn promise_create_expired_with_target_creates_fulfilled_task() {
    let mut state = fresh_state();
    let data = create_data("p-exp", 500, target_tags("nats://worker"));
    let (promise_id, task_id, created) = apply_promise_create(&mut state, &data, 1_000, 1_000);

    assert_eq!(promise_id, "p-exp");
    assert!(created);
    assert_eq!(state.promises["p-exp"].state, "rejected_timedout");
    assert_eq!(task_id, Some("p-exp".to_owned()));
    assert!(state.tasks.contains_key("p-exp"));
    assert_eq!(state.tasks["p-exp"].state, "fulfilled");
    assert_eq!(state.tasks["p-exp"].version, 0);
    assert!(
        !has_execute_msg(&state, "p-exp"),
        "expired create must not enqueue an execute message for retry dispatch"
    );
}

// ---- P-03.g1: promise.settle rejects unknown states via dispatch decode ----

#[test]
fn promise_settle_unknown_state_returns_400_via_dispatch() {
    for bad_state in ["bogus", "pending"] {
        let mut state = fresh_state();
        apply_promise_create(
            &mut state,
            &create_data("p-settle", 100_000, HashMap::new()),
            1_000,
            1_000,
        );
        let resp = dispatch_json(
            &mut state,
            "promise.settle",
            json!({
                "id": "p-settle",
                "state": bad_state,
                "value": {}
            }),
        );
        assert_eq!(
            resp["head"]["status"], 400,
            "state {bad_state} must be rejected by promise_settle_state validation"
        );
    }
}

// ---- P-04.g1: register_callback rejects awaiter == awaited ----

#[test]
fn register_callback_awaiter_equals_awaited_returns_400_via_dispatch() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("same-id", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    let resp = dispatch_json(
        &mut state,
        "promise.register_callback",
        json!({
            "awaiter": "same-id",
            "awaited": "same-id"
        }),
    );
    assert_eq!(resp["head"]["status"], 400);
}

// ---- P-04.g6: both pending registers callback ----

#[test]
fn register_callback_both_pending_registers_callback() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("awaited-p", 100_000, external_tags()),
        1_000,
        1_000,
    );
    apply_promise_create(
        &mut state,
        &create_data("awaiter-p", 100_000, target_tags("nats://worker")),
        1_000,
        1_000,
    );

    let cb_data = PromiseRegisterCallbackData {
        awaiter: "awaiter-p".to_owned(),
        awaited: "awaited-p".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &make_head("c1"), &cb_data, 1_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert!(
        state
            .callbacks
            .get("awaited-p")
            .map(|awaiters| awaiters.contains(&"awaiter-p".to_owned()))
            .unwrap_or(false),
        "callbacks[awaited] must contain the awaiter when both are pending"
    );
}

// ---- P-04.g7: awaited pending + awaiter settled is a no-op registration ----

#[test]
fn register_callback_awaited_pending_awaiter_settled_is_noop() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("awaited-n", 100_000, target_tags("nats://ext")),
        1_000,
        1_000,
    );
    apply_promise_create(
        &mut state,
        &create_data("awaiter-n", 100_000, target_tags("nats://worker")),
        1_000,
        1_000,
    );
    let settle = PromiseSettleData {
        id: "awaiter-n".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    apply_promise_settle(&mut state, &settle, 2_000);

    let cb_data = PromiseRegisterCallbackData {
        awaiter: "awaiter-n".to_owned(),
        awaited: "awaited-n".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut state, &make_head("c1"), &cb_data, 2_000);
    let v = parse_response(&resp);
    assert_eq!(v["head"]["status"], 200);
    assert!(
        !state
            .callbacks
            .get("awaited-n")
            .map(|awaiters| awaiters.contains(&"awaiter-n".to_owned()))
            .unwrap_or(false),
        "settled awaiter must not be registered when awaited is still pending"
    );
}

// ---- P-05: register_listener rejects empty address ----

#[test]
fn register_listener_empty_address_returns_400_via_dispatch() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("lp", 100_000, target_tags("nats://w")),
        1_000,
        1_000,
    );
    let resp = dispatch_json(
        &mut state,
        "promise.register_listener",
        json!({
            "awaited": "lp",
            "address": ""
        }),
    );
    assert_eq!(resp["head"]["status"], 400);
}
