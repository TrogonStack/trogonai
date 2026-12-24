//! Offline tests closing remaining Lean-vs-implementation gaps (file A).
//!
//! No NATS server or Docker is required. Every test drives the pure
//! state-machine layer directly.

use std::collections::HashMap;

use durable_nats::handler::dispatch;
use durable_nats::promises::{
    apply_promise_create, apply_promise_settle, handle_promise_create,
    handle_promise_register_callback, handle_promise_register_listener,
};
use durable_nats::protocol::{
    PromiseCreateData, PromiseRegisterCallbackData, PromiseRegisterListenerData, PromiseSettleData,
    RawRequest, RequestHead, ScheduleCreateData, Tags, TaskAcquireData, TaskReleaseData,
    TaskSuspendData, Value, VERSION,
};
use durable_nats::schedules::handle_schedule_create;
use durable_nats::store::{OriginState, StoredTask};
use durable_nats::tasks::{handle_task_acquire, handle_task_release, handle_task_suspend};
use serde_json::{json, Value as JsonValue};

const NOW: i64 = 0;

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

fn make_schedule_create(id: &str, cron: &str, promise_id: &str) -> ScheduleCreateData {
    ScheduleCreateData {
        id: id.to_owned(),
        cron: cron.to_owned(),
        promise_id: promise_id.to_owned(),
        promise_timeout: Some(60_000),
        promise_param: Value::default(),
        promise_tags: Tags(HashMap::new()),
    }
}

fn has_execute_msg(state: &OriginState, task_id: &str) -> bool {
    let key = format!("execute:{task_id}");
    state.messages.iter().any(|m| m.key == key)
}

fn has_task_timeout(state: &OriginState) -> bool {
    state
        .timeouts
        .iter()
        .any(|t| t.op == "publish" && t.subject.contains("task"))
}

fn has_promise_timeout_purge(state: &OriginState) -> bool {
    state
        .timeouts
        .iter()
        .any(|t| t.op == "purge" && t.subject.contains("promise"))
}

// ---- 1: schedule.create with cron that never fires ----

#[test]
fn schedule_create_cron_with_no_future_occurrence_returns_400() {
    let mut state = fresh_state();
    let head = make_head("c1");
    let data = make_schedule_create("sched-never", "0 0 31 2 *", "p-{{.id}}");

    let resp = handle_schedule_create(&mut state, &head, &data, NOW);
    let v = parse_response(&resp);

    assert_eq!(v["head"]["status"], 400);
    assert!(
        v["data"]
            .as_str()
            .map(|s| s.contains("no future occurrence"))
            .unwrap_or(false),
        "error must mention no future occurrence, got: {}",
        v["data"]
    );
    assert!(
        !state.schedules.contains_key("sched-never"),
        "invalid schedule must not be stored"
    );
}

// ---- 2-3: register_listener address acceptance (P-05 divergence pin) ----

#[test]
fn register_listener_accepts_nats_subject_address() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("ext-nats", 100_000, external_tags()),
        1_000,
        1_000,
    );

    let address = "_INBOX.test".to_owned();
    let data = PromiseRegisterListenerData {
        awaited: "ext-nats".to_owned(),
        address: address.clone(),
    };
    let resp = handle_promise_register_listener(&mut state, &make_head("c1"), &data, 1_000);
    let v = parse_response(&resp);

    assert_eq!(v["head"]["status"], 200);
    assert!(
        state
            .listeners
            .get("ext-nats")
            .map(|addrs| addrs.contains(&address))
            .unwrap_or(false),
        "listeners must contain the NATS subject address"
    );
}

#[test]
fn register_listener_accepts_http_address_too() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("ext-http", 100_000, external_tags()),
        1_000,
        1_000,
    );

    let address = "https://example.com/hook".to_owned();
    let data = PromiseRegisterListenerData {
        awaited: "ext-http".to_owned(),
        address: address.clone(),
    };
    let resp = handle_promise_register_listener(&mut state, &make_head("c1"), &data, 1_000);
    let v = parse_response(&resp);

    assert_eq!(v["head"]["status"], 200);
    assert!(
        state
            .listeners
            .get("ext-http")
            .map(|addrs| addrs.contains(&address))
            .unwrap_or(false),
        "listeners must contain the HTTP callback address"
    );
}

// ---- 4: task.resumes wire shape (Lean TaskRecord.resumes : Nat) ----

#[test]
fn task_resumes_is_list_of_awaited_ids_on_wire() {
    let stored = StoredTask {
        id: "t-res".to_owned(),
        state: "pending".to_owned(),
        version: 0,
        resumes: vec!["a".to_owned(), "b".to_owned()],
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
    };
    let task = stored.to_task();
    let json = serde_json::to_value(&task).unwrap();

    assert!(
        json["resumes"].is_array(),
        "resumes must serialize as a JSON array"
    );
    assert_eq!(json["resumes"], json!(["a", "b"]));
    assert!(
        !json["resumes"].is_number(),
        "resumes must not be a number on the wire"
    );
}

// ---- 5: search kinds implemented (extension vs Lean stub) ----

#[test]
fn search_kinds_return_200_not_501() {
    for kind in ["promise.search", "task.search", "schedule.search"] {
        let mut state = fresh_state();
        let req = RawRequest {
            kind: kind.to_owned(),
            head: make_head("c1"),
            data: serde_json::value::RawValue::from_string("{}".to_owned()).unwrap(),
        };
        let resp = dispatch(&mut state, &req, None, None, 1_000, false).unwrap();
        let status = parse_response(&resp)["head"]["status"].as_i64().unwrap();
        assert_ne!(status, 501, "kind {kind} must not return Lean stub 501");
        assert_eq!(status, 200, "kind {kind} must return 200 on empty state");
    }
}

// ---- 6: effect-depth pins ----

#[test]
fn promise_create_with_target_arms_retry_timeout_and_execute_msg() {
    let mut state = fresh_state();
    let data = create_data("pc-target", 100_000, target_tags("nats://worker"));
    apply_promise_create(&mut state, &data, 1_000, 1_000);

    assert_eq!(state.tasks["pc-target"].state, "pending");
    assert_eq!(state.tasks["pc-target"].version, 0);
    assert!(
        has_task_timeout(&state),
        "apply_promise_create must arm a task timeout"
    );

    let mut state2 = fresh_state();
    let resp = handle_promise_create(&mut state2, &make_head("c1"), &data, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);
    assert!(has_execute_msg(&state2, "pc-target"));
    assert!(
        has_task_timeout(&state2),
        "handle_promise_create must arm a task timeout"
    );
}

#[test]
fn promise_settle_pending_clears_promise_timeout_and_fulfills_same_id_task() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("ps-target", 100_000, target_tags("nats://worker")),
        1_000,
        1_000,
    );
    state.timeouts.clear();

    let settle = PromiseSettleData {
        id: "ps-target".to_owned(),
        state: "resolved".to_owned(),
        value: Value::default(),
    };
    let (status, _) = apply_promise_settle(&mut state, &settle, 2_000);

    assert_eq!(status, 200);
    assert_eq!(state.tasks["ps-target"].state, "fulfilled");
    assert!(
        has_promise_timeout_purge(&state),
        "settling must purge the promise timeout from state.timeouts"
    );
}

#[test]
fn task_release_arms_retry_timeout_and_execute() {
    let mut state = fresh_state();
    apply_promise_create(
        &mut state,
        &create_data("tr-eff", 100_000, target_tags("nats://worker")),
        1_000,
        1_000,
    );
    state.messages.clear();
    state.timeouts.clear();

    let acquire = TaskAcquireData {
        id: "tr-eff".to_owned(),
        version: Some(0),
        pid: "w1".to_owned(),
        ttl: 5_000,
        declaration: Vec::new(),
    };
    let resp = handle_task_acquire(&mut state, &make_head("c1"), &acquire, 1_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);

    let release = TaskReleaseData {
        id: "tr-eff".to_owned(),
        version: Some(1),
        retry: None,
    };
    let resp = handle_task_release(&mut state, &make_head("c2"), &release, 10_000);
    assert_eq!(parse_response(&resp)["head"]["status"], 200);

    assert_eq!(state.tasks["tr-eff"].state, "pending");
    assert!(
        has_execute_msg(&state, "tr-eff"),
        "release must enqueue execute message"
    );
    assert!(
        has_task_timeout(&state),
        "release must arm a task retry timeout"
    );
}

// ---- 7: cross-origin ids (register_callback, task.suspend) ----
//
// Spec 400s lexically on a cross-origin `Ident` before any read. We partition
// physically per `head.origin`, one document per origin, so a promise living
// in another origin's document is simply absent from this one.

#[test]
fn register_callback_awaited_in_different_origin_is_not_found_and_leaves_state_untouched() {
    let mut origin_a = OriginState::new("origin-a");
    apply_promise_create(
        &mut origin_a,
        &create_data("shared-awaited", 100_000, external_tags()),
        NOW,
        NOW,
    );

    let mut origin_b = OriginState::new("origin-b");
    apply_promise_create(
        &mut origin_b,
        &create_data("awaiter-b", 100_000, target_tags("nats://worker")),
        NOW,
        NOW,
    );

    let data = PromiseRegisterCallbackData {
        awaiter: "awaiter-b".to_owned(),
        awaited: "shared-awaited".to_owned(),
    };
    let resp = handle_promise_register_callback(&mut origin_b, &make_head("c1"), &data, NOW);
    let v = parse_response(&resp);

    assert_eq!(v["head"]["status"], 404);
    assert!(
        !origin_b.callbacks.contains_key("shared-awaited"),
        "a foreign-origin awaited must not register a callback in this origin"
    );
    assert!(
        origin_b.promises["awaiter-b"].is_pending(),
        "the awaiter in origin B must be untouched by a request naming a foreign awaited"
    );
    assert!(
        origin_a.promises["shared-awaited"].is_pending(),
        "origin A's promise must be untouched by a request against origin B"
    );
}

#[test]
fn task_suspend_awaited_in_different_origin_is_unprocessable_and_leaves_state_untouched() {
    let mut origin_a = OriginState::new("origin-a");
    apply_promise_create(
        &mut origin_a,
        &create_data("shared-awaited-2", 100_000, external_tags()),
        NOW,
        NOW,
    );

    let mut origin_b = OriginState::new("origin-b");
    apply_promise_create(
        &mut origin_b,
        &create_data("task-b", 100_000, target_tags("nats://worker")),
        NOW,
        NOW,
    );
    origin_b.tasks.insert(
        "task-b".to_owned(),
        StoredTask {
            id: "task-b".to_owned(),
            state: "acquired".to_owned(),
            version: 1,
            resumes: Vec::new(),
            ttl: Some(5_000),
            pid: Some("worker-1".to_owned()),
            timeout_at: Some(NOW + 5_000),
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
        id: "task-b".to_owned(),
        version: Some(1),
        actions: Vec::new(),
        parsed_actions: vec![PromiseRegisterCallbackData {
            awaiter: "task-b".to_owned(),
            awaited: "shared-awaited-2".to_owned(),
        }],
    };
    let resp = handle_task_suspend(&mut origin_b, &make_head("c1"), &data, NOW);
    let v = parse_response(&resp);

    assert_eq!(v["head"]["status"], 422);
    assert_eq!(
        origin_b.tasks["task-b"].state, "acquired",
        "a cross-origin awaited must not suspend the task"
    );
    assert!(
        !origin_b.callbacks.contains_key("shared-awaited-2"),
        "a foreign-origin awaited must not register a callback in this origin"
    );
    assert!(
        origin_a.promises["shared-awaited-2"].is_pending(),
        "origin A's promise must be untouched by a request against origin B"
    );
}
