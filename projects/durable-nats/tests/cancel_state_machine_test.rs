//! State-machine acceptance tests for durable run cancellation.
//!
//! These tests drive the public dispatch entry point with the same envelopes
//! a caller sends, without a broker. Transport and live-engine races are in
//! `cancel_connect_live_test.rs`.

use std::collections::HashMap;

use durable_nats::engine::{EngineInfo, RUN_CANCELLATION_CAPABILITY};
use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::store::{OriginState, StoredPromise};
use serde_json::{json, Value as Json};

const NOW: i64 = 1_700_000_000_000;
const ORIGIN: &str = "cancel-origin";
const TIMEOUT: i64 = NOW + 3_600_000;

#[test]
fn cancellation_capability_is_advertised() {
    assert!(EngineInfo::current()
        .capabilities
        .iter()
        .any(|capability| capability == RUN_CANCELLATION_CAPABILITY));
}

fn head() -> RequestHead {
    RequestHead {
        corr_id: "test".to_owned(),
        version: VERSION.to_owned(),
        origin: ORIGIN.to_owned(),
        debug_time: None,
    }
}

fn call(state: &mut OriginState, kind: &str, data: Json, now: i64) -> Json {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: head(),
        data: serde_json::value::RawValue::from_string(data.to_string()).unwrap(),
    };
    serde_json::from_slice(&dispatch(state, &req, None, None, now, false).unwrap()).unwrap()
}

fn create_run(state: &mut OriginState, id: &str, now: i64) -> Json {
    call(
        state,
        "promise.create",
        json!({
            "id": id,
            "timeoutAt": TIMEOUT,
            "param": {"data": "cGFyYW0="},
            "tags": {"workflow:target": "nats://workers"}
        }),
        now,
    )
}

fn create_child(
    state: &mut OriginState,
    parent: &str,
    child: &str,
    now: i64,
    extra_tags: Json,
) -> Json {
    let mut tags = json!({
        "workflow:parent": parent,
        "workflow:target": "nats://workers",
        "workflow:fn": "child"
    });
    for (key, value) in extra_tags.as_object().unwrap() {
        tags[key] = value.clone();
    }
    call(
        state,
        "promise.create",
        json!({
            "id": child,
            "timeoutAt": TIMEOUT,
            "param": {},
            "tags": tags,
        }),
        now,
    )
}

fn acquire(state: &mut OriginState, id: &str, pid: &str, version: i32, now: i64) -> i32 {
    let response = call(
        state,
        "task.acquire",
        json!({"id": id, "version": version, "pid": pid, "ttl": 60_000}),
        now,
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["task"]["version"].as_i64().unwrap() as i32
}

fn suspend_on(state: &mut OriginState, id: &str, version: i32, awaited: &str, now: i64) -> Json {
    call(
        state,
        "task.suspend",
        json!({
            "id": id,
            "version": version,
            "actions": [{
                "kind": "promise.register_callback",
                "head": {"corrId": "suspend", "version": VERSION},
                "data": {"awaiter": id, "awaited": awaited}
            }]
        }),
        now,
    )
}

fn cancel(state: &mut OriginState, id: &str, cancel_id: &str, code: &str, now: i64) -> Json {
    call(
        state,
        "cancel.request",
        json!({
            "id": id,
            "cancelId": cancel_id,
            "reason": {"version": 1, "code": code, "detail": "requested by test"},
            "requester": "tester"
        }),
        now,
    )
}

fn cancel_with_body(
    state: &mut OriginState,
    id: &str,
    cancel_id: &str,
    reason: Json,
    requester: Option<&str>,
    now: i64,
) -> Json {
    let mut data = json!({"id": id, "cancelId": cancel_id, "reason": reason});
    if let Some(requester) = requester {
        data["requester"] = json!(requester);
    }
    call(state, "cancel.request", data, now)
}

fn inspect(state: &mut OriginState, id: &str, now: i64) -> Json {
    call(state, "run.inspect", json!({"id": id}), now)
}

fn get_cancel(state: &mut OriginState, id: &str, now: i64) -> Json {
    call(state, "cancel.get", json!({"id": id}), now)
}

fn create_marker(state: &mut OriginState, owner: &str, now: i64) -> Json {
    call(
        state,
        "promise.create",
        json!({
            "id": format!("{owner}/inflight/0"),
            "timeoutAt": TIMEOUT,
            "param": {},
            "tags": {"workflow:marker": "inflight", "workflow:fn": "charge"}
        }),
        now,
    )
}

fn create_tagged(state: &mut OriginState, id: &str, tags: Json, now: i64) -> Json {
    call(
        state,
        "promise.create",
        json!({
            "id": id,
            "timeoutAt": TIMEOUT,
            "param": {},
            "tags": tags
        }),
        now,
    )
}

fn insert_pending_marker(state: &mut OriginState, id: &str, now: i64) {
    state.promises.insert(
        id.to_owned(),
        StoredPromise {
            id: id.to_owned(),
            state: "pending".to_owned(),
            param: Default::default(),
            value: Default::default(),
            tags: HashMap::from([
                ("workflow:marker".to_owned(), "inflight".to_owned()),
                ("workflow:fn".to_owned(), "charge".to_owned()),
            ]),
            timeout_at: TIMEOUT,
            created_at: now,
            settled_at: None,
            settlement_seq: None,
        },
    );
}

fn execute_keys(state: &OriginState) -> Vec<String> {
    state
        .messages
        .iter()
        .filter(|message| message.key.starts_with("execute:"))
        .map(|message| message.key.clone())
        .collect()
}

#[test]
fn cancel_pending_never_acquired_settles_once_and_blocks_acquire() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(create_run(&mut state, "run-1", NOW)["head"]["status"], 200);
    assert!(state.tasks.contains_key("run-1"));

    let response = cancel(&mut state, "run-1", "cancel-1", "user_request", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    let record = &response["data"]["cancellation"];
    assert_eq!(record["winner"], "canceled");
    assert_eq!(record["stage"], "accepted");
    assert_eq!(record["rootState"], "rejected_canceled");
    assert_eq!(record["effect"]["certainty"], "none");
    assert!(record["lease"].is_null());
    assert_eq!(record["reason"]["requester"], "tester");
    assert_eq!(record["reason"]["requesterAuthenticated"], false);
    assert_eq!(record["reason"]["requestedAt"], NOW);
    assert_eq!(record["acceptedAt"], NOW);
    assert_eq!(response["data"]["created"], true);
    assert_eq!(response["data"]["promise"]["state"], "rejected_canceled");

    assert_eq!(state.promises["run-1"].state, "rejected_canceled");
    assert_eq!(state.tasks["run-1"].state, "fulfilled");
    assert!(state.tasks["run-1"].pid.is_none());
    assert!(state.timeouts.iter().any(|timeout| timeout.op == "purge"));
    assert_eq!(execute_keys(&state), vec!["execute:run-1".to_owned()]);

    let acquire = call(
        &mut state,
        "task.acquire",
        json!({"id": "run-1", "version": 1, "pid": "worker", "ttl": 1000}),
        NOW,
    );
    assert_eq!(acquire["head"]["status"], 409, "{acquire}");

    let retry = cancel(&mut state, "run-1", "cancel-1", "user_request", NOW + 1);
    assert_eq!(retry["head"]["status"], 200, "{retry}");
    assert_eq!(retry["data"]["created"], false);
    assert_eq!(retry["data"]["cancellation"], *record);
    assert_eq!(
        get_cancel(&mut state, "run-1", NOW)["data"]["cancellation"],
        *record
    );
}

#[test]
fn cancel_acquired_records_lease_and_drives_ack_and_reconcile() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "run-2", NOW);
    let version = acquire(&mut state, "run-2", "worker-a", 0, NOW);
    create_marker(&mut state, "run-2", NOW);

    let response = cancel(&mut state, "run-2", "cancel-2", "operator", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    let record = &response["data"]["cancellation"];
    assert_eq!(record["lease"]["pid"], "worker-a");
    assert_eq!(record["lease"]["version"], version);
    assert_eq!(record["effect"]["certainty"], "unknown");
    assert_eq!(record["stage"], "accepted");

    let inspected = inspect(&mut state, "run-2", NOW);
    assert_eq!(inspected["data"]["reason"]["kind"], "interrupted");
    assert_eq!(inspected["data"]["reason"]["action"], "reconcile_effect");
    assert_eq!(inspected["data"]["reason"]["authority"], "unknown");
    assert_eq!(inspected["data"]["reason"]["markerId"], "run-2/inflight/0");
    assert_eq!(inspected["data"]["cancellation"]["cancelId"], "cancel-2");

    let wrong_ack = call(
        &mut state,
        "cancel.ack",
        json!({
            "id": "run-2",
            "pid": "worker-b",
            "version": version,
            "effect": {"certainty": "none"},
            "cleanup": {"outcome": "completed"}
        }),
        NOW,
    );
    assert_eq!(wrong_ack["head"]["status"], 409, "{wrong_ack}");
    assert_eq!(wrong_ack["data"]["code"], "lease_holder_mismatch");

    let heartbeat = call(
        &mut state,
        "task.heartbeat",
        json!({"pid": "worker-a", "tasks": [{"id": "run-2", "version": version}]}),
        NOW,
    );
    assert_eq!(heartbeat["head"]["status"], 200, "{heartbeat}");
    assert_eq!(
        heartbeat["data"]["cancellations"][0]["stage"],
        "worker_observed"
    );
    assert_eq!(
        get_cancel(&mut state, "run-2", NOW)["data"]["cancellation"]["stage"],
        "worker_observed"
    );
    assert_eq!(
        get_cancel(&mut state, "run-2", NOW)["data"]["cancellation"]["workerObservedAt"],
        NOW
    );

    let ack_body = json!({
        "id": "run-2",
        "pid": "worker-a",
        "version": version,
        "effect": {"certainty": "completed", "evidence": "provider receipt 7"},
        "cleanup": {"outcome": "completed"}
    });
    let ack = call(&mut state, "cancel.ack", ack_body.clone(), NOW + 1);
    assert_eq!(ack["head"]["status"], 200, "{ack}");
    assert_eq!(ack["data"]["cancellation"]["stage"], "acknowledged");
    assert_eq!(
        ack["data"]["cancellation"]["effect"]["certainty"],
        "completed"
    );
    assert_eq!(
        ack["data"]["cancellation"]["worker"]["cleanup"]["outcome"],
        "completed"
    );
    assert_eq!(ack["data"]["cancellation"]["acknowledgedAt"], NOW + 1);

    let ack_retry = call(&mut state, "cancel.ack", ack_body, NOW + 2);
    assert_eq!(ack_retry["head"]["status"], 200, "{ack_retry}");
    assert_eq!(ack_retry["data"]["cancellation"]["acknowledgedAt"], NOW + 1);

    let ack_conflict = call(
        &mut state,
        "cancel.ack",
        json!({
            "id": "run-2",
            "pid": "worker-a",
            "version": version,
            "effect": {"certainty": "none"},
            "cleanup": {"outcome": "completed"}
        }),
        NOW + 2,
    );
    assert_eq!(ack_conflict["head"]["status"], 409, "{ack_conflict}");
    assert_eq!(ack_conflict["data"]["code"], "ack_conflict");

    let reconcile_body = json!({
        "id": "run-2",
        "outcome": "effect_kept",
        "evidence": "provider shows the charge"
    });
    let reconciled = call(
        &mut state,
        "cancel.reconcile",
        reconcile_body.clone(),
        NOW + 3,
    );
    assert_eq!(reconciled["head"]["status"], 200, "{reconciled}");
    assert_eq!(reconciled["data"]["cancellation"]["stage"], "reconciled");
    assert_eq!(
        reconciled["data"]["cancellation"]["reconciliation"]["outcome"],
        "effect_kept"
    );
    assert_eq!(
        reconciled["data"]["cancellation"]["effect"]["certainty"],
        "completed"
    );

    let reconcile_retry = call(&mut state, "cancel.reconcile", reconcile_body, NOW + 4);
    assert_eq!(reconcile_retry["head"]["status"], 200, "{reconcile_retry}");
    assert_eq!(
        reconcile_retry["data"]["cancellation"]["reconciledAt"],
        NOW + 3
    );

    let reconcile_conflict = call(
        &mut state,
        "cancel.reconcile",
        json!({"id": "run-2", "outcome": "no_effect", "evidence": "different"}),
        NOW + 4,
    );
    assert_eq!(
        reconcile_conflict["head"]["status"], 409,
        "{reconcile_conflict}"
    );
    assert_eq!(reconcile_conflict["data"]["code"], "reconcile_conflict");
}

#[test]
fn cancel_propagates_to_pending_normal_children_recursively() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    let version = acquire(&mut state, "root", "worker", 0, NOW);
    create_child(&mut state, "root", "root.0", NOW, json!({}));
    create_child(&mut state, "root.0", "root.0.0", NOW, json!({}));
    create_child(&mut state, "root.0", "root.0.1", NOW, json!({}));
    assert_eq!(
        suspend_on(&mut state, "root", version, "root.0", NOW)["head"]["status"],
        200
    );

    let response = cancel(&mut state, "root", "root-cancel", "cascade", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    let record = &response["data"]["cancellation"];
    assert_eq!(record["children"].as_array().unwrap().len(), 1);
    assert_eq!(record["children"][0]["id"], "root.0");
    assert_eq!(record["children"][0]["canceled"], true);
    assert_eq!(record["children"][0]["state"], "rejected_canceled");
    assert_eq!(record["children"][0]["stage"], "accepted");
    assert_eq!(record["children"][0]["cancelId"], "root-cancel");
    assert!(record["detached"].as_array().unwrap().is_empty());

    for id in ["root", "root.0", "root.0.0", "root.0.1"] {
        assert_eq!(state.promises[id].state, "rejected_canceled", "{id}");
        assert_eq!(state.tasks[id].state, "fulfilled", "{id}");
    }
    let child_record = get_cancel(&mut state, "root.0", NOW);
    assert_eq!(child_record["data"]["cancellation"]["rootId"], "root");
    assert_eq!(
        child_record["data"]["cancellation"]["rootCancelId"],
        "root-cancel"
    );
    assert_eq!(
        child_record["data"]["cancellation"]["children"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(state.tasks["root"].state, "fulfilled");
    assert!(!state.callbacks.contains_key("root.0"));
}

#[test]
fn cancel_suspended_on_timer_purges_it_and_external_wait_stays_independent() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root-timer", NOW);
    let version = acquire(&mut state, "root-timer", "worker", 0, NOW);
    call(
        &mut state,
        "promise.create",
        json!({
            "id": "root-timer.0",
            "timeoutAt": NOW + 60_000,
            "param": {},
            "tags": {"workflow:parent": "root-timer", "workflow:timer": "true"}
        }),
        NOW,
    );
    assert_eq!(
        suspend_on(&mut state, "root-timer", version, "root-timer.0", NOW)["head"]["status"],
        200
    );
    let response = cancel(&mut state, "root-timer", "timer-cancel", "stop", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(state.promises["root-timer"].state, "rejected_canceled");
    assert_eq!(state.promises["root-timer.0"].state, "rejected_canceled");
    assert!(state.timeouts.iter().any(|timeout| timeout.op == "purge"));

    let late_timeout = RawRequest {
        kind: "promise.timeout".to_owned(),
        head: head(),
        data: serde_json::value::RawValue::from_string(
            json!({"id": "root-timer.0", "timeoutAt": NOW + 60_000}).to_string(),
        )
        .unwrap(),
    };
    assert!(dispatch(&mut state, &late_timeout, None, None, NOW + 60_000, false).is_none());
    assert_eq!(state.promises["root-timer"].state, "rejected_canceled");
    assert_eq!(state.tasks["root-timer"].state, "fulfilled");

    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root-wait", NOW);
    let version = acquire(&mut state, "root-wait", "worker", 0, NOW);
    call(
        &mut state,
        "promise.create",
        json!({
            "id": "approval-1",
            "timeoutAt": TIMEOUT,
            "param": {},
            "tags": {"workflow:external": "true"}
        }),
        NOW,
    );
    assert_eq!(
        suspend_on(&mut state, "root-wait", version, "approval-1", NOW)["head"]["status"],
        200
    );
    let response = cancel(&mut state, "root-wait", "wait-cancel", "stop", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(state.promises["root-wait"].state, "rejected_canceled");
    assert_eq!(state.promises["approval-1"].state, "pending");
    assert!(!state.cancellations.contains_key("approval-1"));

    call(
        &mut state,
        "promise.settle",
        json!({"id": "approval-1", "state": "resolved", "value": {"data": "b2s="}}),
        NOW + 1,
    );
    assert_eq!(state.tasks["root-wait"].state, "fulfilled");
    assert_eq!(state.promises["root-wait"].state, "rejected_canceled");
}

#[test]
fn cancel_and_fulfill_have_one_winner_in_both_commit_orders() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "run-fulfill-first", NOW);
    let version = acquire(&mut state, "run-fulfill-first", "worker", 0, NOW);
    let fulfilled = call(
        &mut state,
        "task.fulfill",
        json!({
            "id": "run-fulfill-first",
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "fulfill", "version": VERSION},
                "data": {"id": "run-fulfill-first", "state": "resolved", "value": {"data": "b2s="}}
            }
        }),
        NOW,
    );
    assert_eq!(fulfilled["head"]["status"], 200, "{fulfilled}");
    let settled_at = state.promises["run-fulfill-first"].settled_at;
    let response = cancel(
        &mut state,
        "run-fulfill-first",
        "cancel-after",
        "too_late",
        NOW + 1,
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(
        response["data"]["cancellation"]["winner"],
        "completed_before_cancel"
    );
    assert_eq!(response["data"]["cancellation"]["rootState"], "resolved");
    assert_eq!(
        response["data"]["cancellation"]["settledAt"],
        json!(settled_at)
    );
    assert_eq!(state.promises["run-fulfill-first"].state, "resolved");

    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "run-cancel-first", NOW);
    let version = acquire(&mut state, "run-cancel-first", "worker", 0, NOW);
    let response = cancel(&mut state, "run-cancel-first", "cancel-first", "stop", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    let fulfill = call(
        &mut state,
        "task.fulfill",
        json!({
            "id": "run-cancel-first",
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "fulfill", "version": VERSION},
                "data": {"id": "run-cancel-first", "state": "resolved", "value": {}}
            }
        }),
        NOW + 1,
    );
    assert_eq!(fulfill["head"]["status"], 409, "{fulfill}");
    assert_eq!(
        state.promises["run-cancel-first"].state,
        "rejected_canceled"
    );
    assert_eq!(
        get_cancel(&mut state, "run-cancel-first", NOW)["data"]["cancellation"]["winner"],
        "canceled"
    );
}

#[test]
fn cancel_already_settled_retains_first_record_and_typed_retry_conflict() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "done", NOW);
    call(
        &mut state,
        "promise.settle",
        json!({"id": "done", "state": "resolved", "value": {"data": "b2s="}}),
        NOW,
    );
    let settled_at = state.promises["done"].settled_at;

    let first = cancel_with_body(
        &mut state,
        "done",
        "cancel-a",
        json!({"version": 1, "code": "first", "detail": "one"}),
        Some("alice"),
        NOW + 1,
    );
    assert_eq!(first["head"]["status"], 200, "{first}");
    assert_eq!(
        first["data"]["cancellation"]["winner"],
        "completed_before_cancel"
    );
    assert_eq!(first["data"]["cancellation"]["rootState"], "resolved");
    assert_eq!(
        first["data"]["cancellation"]["settledAt"],
        json!(settled_at)
    );
    assert_eq!(first["data"]["cancellation"]["lease"], Json::Null);
    assert_eq!(state.promises["done"].state, "resolved");

    let same = cancel_with_body(
        &mut state,
        "done",
        "cancel-a",
        json!({"version": 1, "code": "first", "detail": "one"}),
        Some("alice"),
        NOW + 2,
    );
    assert_eq!(same["head"]["status"], 200, "{same}");
    assert_eq!(same["data"]["created"], false);
    assert_eq!(same["data"]["cancellation"], first["data"]["cancellation"]);

    let conflict = cancel_with_body(
        &mut state,
        "done",
        "cancel-a",
        json!({"version": 1, "code": "second", "detail": "two"}),
        Some("alice"),
        NOW + 2,
    );
    assert_eq!(conflict["head"]["status"], 409, "{conflict}");
    assert_eq!(conflict["data"]["code"], "cancel_id_conflict");
    assert_eq!(
        conflict["data"]["cancellation"],
        first["data"]["cancellation"]
    );

    let other_caller = cancel_with_body(
        &mut state,
        "done",
        "cancel-b",
        json!({"version": 1, "code": "second", "detail": "two"}),
        Some("bob"),
        NOW + 3,
    );
    assert_eq!(other_caller["head"]["status"], 200, "{other_caller}");
    assert_eq!(other_caller["data"]["created"], false);
    assert_eq!(
        other_caller["data"]["cancellation"],
        first["data"]["cancellation"]
    );
    assert_eq!(state.promises["done"].state, "resolved");
    assert_eq!(state.promises["done"].settled_at, settled_at);
}

#[test]
fn detached_children_are_independent_and_normal_late_creates_are_fenced() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_child(&mut state, "root", "root.0", NOW, json!({}));
    create_child(
        &mut state,
        "root",
        "root.d0",
        NOW,
        json!({"workflow:scope": "global"}),
    );

    let before = execute_keys(&state).len();
    let response = cancel(&mut state, "root", "root-cancel", "stop", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    let record = &response["data"]["cancellation"];
    assert_eq!(record["children"].as_array().unwrap().len(), 1);
    assert_eq!(record["children"][0]["id"], "root.0");
    assert_eq!(record["detached"].as_array().unwrap().len(), 1);
    assert_eq!(record["detached"][0]["id"], "root.d0");
    assert_eq!(record["detached"][0]["state"], "pending");
    assert_eq!(state.promises["root.d0"].state, "pending");
    assert!(!state.cancellations.contains_key("root.d0"));
    assert!(execute_keys(&state).len() <= before + 1);

    let late_normal = create_child(&mut state, "root", "root.1", NOW, json!({}));
    assert_eq!(late_normal["head"]["status"], 409, "{late_normal}");
    assert_eq!(late_normal["data"]["code"], "parent_canceled");
    assert!(!state.promises.contains_key("root.1"));
    assert!(!state.tasks.contains_key("root.1"));
    assert!(!execute_keys(&state)
        .iter()
        .any(|key| key == "execute:root.1"));

    let late_task = call(
        &mut state,
        "task.create",
        json!({
            "pid": "late-worker",
            "ttl": 1000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "late", "version": VERSION},
                "data": {
                    "id": "root.2",
                    "timeoutAt": TIMEOUT,
                    "param": {},
                    "tags": {"workflow:parent": "root", "workflow:target": "nats://workers"}
                }
            }
        }),
        NOW,
    );
    assert_eq!(late_task["head"]["status"], 409, "{late_task}");
    assert_eq!(late_task["data"]["code"], "parent_canceled");
    assert!(!state.promises.contains_key("root.2"));
    assert!(!state.tasks.contains_key("root.2"));

    let late_detached = create_child(
        &mut state,
        "root",
        "root.d1",
        NOW,
        json!({"workflow:scope": "global"}),
    );
    assert_eq!(late_detached["head"]["status"], 200, "{late_detached}");
    assert!(state.promises.contains_key("root.d1"));
    assert_eq!(state.promises["root.d1"].state, "pending");
    let detached_acquire = call(
        &mut state,
        "task.acquire",
        json!({"id": "root.d1", "version": 0, "pid": "detached-worker", "ttl": 1000}),
        NOW,
    );
    assert_eq!(
        detached_acquire["head"]["status"], 200,
        "{detached_acquire}"
    );
}

#[test]
fn cancel_propagates_to_parent_tagged_children_and_skips_internal_markers() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_child(&mut state, "root", "child-a", NOW, json!({}));
    call(
        &mut state,
        "promise.create",
        json!({
            "id": "root.version.change-1",
            "timeoutAt": TIMEOUT,
            "param": {},
            "tags": {"workflow:parent": "root", "workflow:version": "change-1"}
        }),
        NOW,
    );
    call(
        &mut state,
        "promise.create",
        json!({
            "id": "external-approval",
            "timeoutAt": TIMEOUT,
            "param": {},
            "tags": {"workflow:parent": "root", "workflow:external": "true"}
        }),
        NOW,
    );

    let response = cancel(&mut state, "root", "c", "stop", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(state.promises["child-a"].state, "rejected_canceled");
    assert!(state.cancellations.contains_key("child-a"));
    assert_eq!(state.promises["root.version.change-1"].state, "pending");
    assert!(!state.cancellations.contains_key("root.version.change-1"));
    assert_eq!(state.promises["external-approval"].state, "pending");
    assert!(!state.cancellations.contains_key("external-approval"));
    assert_eq!(
        response["data"]["cancellation"]["children"][0]["id"],
        "child-a"
    );
}

#[test]
fn cancel_retry_after_lost_reply_returns_retained_record() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "retry-run", NOW);
    let first = cancel(&mut state, "retry-run", "same-op", "first", NOW);
    assert_eq!(first["head"]["status"], 200, "{first}");
    let second = cancel(&mut state, "retry-run", "same-op", "first", NOW + 5);
    assert_eq!(second["head"]["status"], 200, "{second}");
    assert_eq!(second["data"]["created"], false);
    assert_eq!(
        second["data"]["cancellation"],
        first["data"]["cancellation"]
    );
    assert_eq!(second["data"]["cancellation"]["acceptedAt"], NOW);
    assert_eq!(second["data"]["cancellation"]["reason"]["code"], "first");
}

#[test]
fn cancel_ack_requires_a_recorded_acquisition_and_reconcile_is_idempotent() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "never-acquired", NOW);
    let response = cancel(&mut state, "never-acquired", "c", "stop", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert!(response["data"]["cancellation"]["lease"].is_null());

    let ack = call(
        &mut state,
        "cancel.ack",
        json!({
            "id": "never-acquired",
            "pid": "any",
            "version": 0,
            "effect": {"certainty": "unknown"},
            "cleanup": {"outcome": "skipped"}
        }),
        NOW,
    );
    assert_eq!(ack["head"]["status"], 409, "{ack}");
    assert_eq!(ack["data"]["code"], "not_acquired");

    let reconcile = call(
        &mut state,
        "cancel.reconcile",
        json!({"id": "never-acquired", "outcome": "no_effect", "evidence": "no worker existed"}),
        NOW,
    );
    assert_eq!(reconcile["head"]["status"], 200, "{reconcile}");
    assert_eq!(reconcile["data"]["cancellation"]["stage"], "reconciled");
    assert_eq!(
        reconcile["data"]["cancellation"]["effect"]["certainty"],
        "none"
    );

    let late_ack = call(
        &mut state,
        "cancel.ack",
        json!({
            "id": "never-acquired",
            "pid": "any",
            "version": 0,
            "effect": {"certainty": "unknown"},
            "cleanup": {"outcome": "skipped"}
        }),
        NOW + 1,
    );
    assert_eq!(late_ack["head"]["status"], 409, "{late_ack}");
    assert_eq!(late_ack["data"]["code"], "not_acquired");
}

#[test]
fn cancel_rejects_unsupported_reason_version_and_missing_records() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "run", NOW);
    let unsupported = call(
        &mut state,
        "cancel.request",
        json!({
            "id": "run",
            "cancelId": "c",
            "reason": {"version": 2, "code": "x", "detail": ""}
        }),
        NOW,
    );
    assert_eq!(unsupported["head"]["status"], 400, "{unsupported}");
    assert_eq!(unsupported["data"]["code"], "unsupported_reason_version");

    let missing = cancel(&mut state, "missing", "c", "x", NOW);
    assert_eq!(missing["head"]["status"], 404, "{missing}");
    assert_eq!(missing["data"]["code"], "not_found");
    let get = get_cancel(&mut state, "missing", NOW);
    assert_eq!(get["head"]["status"], 404, "{get}");
    assert_eq!(get["data"]["code"], "not_found");
    assert!(!state.cancellations.contains_key("missing"));
}

#[test]
fn inspect_reports_reconciliation_for_pending_marker_under_a_child() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_child(&mut state, "root", "root.0", NOW, json!({}));
    create_marker(&mut state, "root.0", NOW);
    let response = cancel(&mut state, "root", "c", "stop", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(
        response["data"]["cancellation"]["effect"]["certainty"],
        "unknown"
    );
    let inspected = inspect(&mut state, "root", NOW);
    assert_eq!(inspected["data"]["reason"]["kind"], "interrupted");
    assert_eq!(inspected["data"]["reason"]["markerId"], "root.0/inflight/0");
    assert_eq!(
        inspected["data"]["cancellation"]["effect"]["certainty"],
        "unknown"
    );
}

fn fulfill_run(state: &mut OriginState, id: &str, version: i32, now: i64) {
    let fulfilled = call(
        state,
        "task.fulfill",
        json!({
            "id": id,
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "fulfill", "version": VERSION},
                "data": {"id": id, "state": "resolved", "value": {"data": "b2s="}}
            }
        }),
        now,
    );
    assert_eq!(fulfilled["head"]["status"], 200, "{fulfilled}");
}

#[test]
fn a_cancel_that_lost_to_completion_does_not_fence_children() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "parent", NOW);
    let version = acquire(&mut state, "parent", "worker", 0, NOW);
    let child = create_child(&mut state, "parent", "parent.0", NOW, json!({}));
    assert_eq!(child["head"]["status"], 200, "{child}");
    fulfill_run(&mut state, "parent", version, NOW + 1);

    let response = cancel(&mut state, "parent", "late-cancel", "too_late", NOW + 2);
    assert_eq!(
        response["data"]["cancellation"]["winner"],
        "completed_before_cancel"
    );

    let retry = create_child(&mut state, "parent", "parent.0", NOW + 3, json!({}));
    assert_eq!(retry["head"]["status"], 200, "{retry}");
    assert_eq!(retry["data"]["promise"]["id"], "parent.0");

    let later = create_child(&mut state, "parent", "parent.1", NOW + 3, json!({}));
    assert_eq!(later["head"]["status"], 200, "{later}");
    assert!(state.promises.contains_key("parent.1"));
}

#[test]
fn an_ack_after_reconciliation_keeps_the_reconciled_effect() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "run-r", NOW);
    let version = acquire(&mut state, "run-r", "worker-a", 0, NOW);
    create_marker(&mut state, "run-r", NOW);
    let response = cancel(&mut state, "run-r", "cancel-r", "operator", NOW);
    assert_eq!(response["head"]["status"], 200, "{response}");

    let reconciled = call(
        &mut state,
        "cancel.reconcile",
        json!({"id": "run-r", "outcome": "no_effect", "evidence": "provider has no charge"}),
        NOW + 1,
    );
    assert_eq!(reconciled["head"]["status"], 200, "{reconciled}");
    assert_eq!(
        reconciled["data"]["cancellation"]["effect"]["certainty"],
        "none"
    );

    let ack = call(
        &mut state,
        "cancel.ack",
        json!({
            "id": "run-r",
            "pid": "worker-a",
            "version": version,
            "effect": {"certainty": "completed", "evidence": "worker saw a receipt"},
            "cleanup": {"outcome": "completed"}
        }),
        NOW + 2,
    );
    assert_eq!(ack["head"]["status"], 200, "{ack}");
    let record = &ack["data"]["cancellation"];
    assert_eq!(record["stage"], "reconciled");
    assert_eq!(record["effect"]["certainty"], "none");
    assert_eq!(record["effect"]["evidence"], "provider has no charge");
    assert_eq!(record["worker"]["effect"]["certainty"], "completed");
    assert_eq!(record["acknowledgedAt"], NOW + 2);
    assert_eq!(
        get_cancel(&mut state, "run-r", NOW + 3)["data"]["cancellation"]["effect"]["certainty"],
        "none"
    );
}

#[test]
fn heartbeat_sends_no_notice_for_a_cancel_that_lost_to_completion() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "run-h", NOW);
    let version = acquire(&mut state, "run-h", "worker", 0, NOW);
    fulfill_run(&mut state, "run-h", version, NOW + 1);
    let response = cancel(&mut state, "run-h", "late-cancel", "too_late", NOW + 2);
    assert_eq!(
        response["data"]["cancellation"]["winner"],
        "completed_before_cancel"
    );

    let heartbeat = call(
        &mut state,
        "task.heartbeat",
        json!({"pid": "worker", "tasks": [{"id": "run-h", "version": version}]}),
        NOW + 3,
    );
    assert_eq!(heartbeat["head"]["status"], 200, "{heartbeat}");
    let notices = &heartbeat["data"]["cancellations"];
    assert!(
        notices.is_null() || notices.as_array().is_some_and(Vec::is_empty),
        "{heartbeat}"
    );
}

#[test]
fn task_fence_create_cannot_bypass_a_canceled_parent() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_run(&mut state, "other", NOW);
    let other_version = acquire(&mut state, "other", "worker-b", 0, NOW);
    assert_eq!(
        cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
        200
    );

    let response = call(
        &mut state,
        "task.fence",
        json!({
            "id": "other",
            "version": other_version,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "inner", "version": VERSION},
                "data": {
                    "id": "root/late",
                    "timeoutAt": TIMEOUT,
                    "param": {},
                    "tags": {
                        "workflow:parent": "root",
                        "workflow:target": "nats://workers"
                    }
                }
            }
        }),
        NOW,
    );

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(
        response["data"]["action"]["head"]["status"], 409,
        "{response}"
    );
    assert_eq!(
        response["data"]["action"]["data"]["code"], "parent_canceled",
        "{response}"
    );
    assert!(!state.promises.contains_key("root/late"), "{response}");
    assert!(!state.tasks.contains_key("root/late"), "{response}");
}

#[test]
fn inflight_markers_are_fenced_by_their_canceled_owner_without_a_parent_tag() {
    for id in ["root/inflight/0", "root.inflight.0"] {
        let mut state = OriginState::new(ORIGIN);
        create_run(&mut state, "root", NOW);
        assert_eq!(
            cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
            200
        );

        let response = create_tagged(
            &mut state,
            id,
            json!({"workflow:marker": "inflight", "workflow:fn": "charge"}),
            NOW,
        );

        assert_eq!(response["head"]["status"], 409, "{id}: {response}");
        assert_eq!(
            response["data"]["code"], "parent_canceled",
            "{id}: {response}"
        );
        assert!(!state.promises.contains_key(id), "{id}: {response}");
    }
}

#[test]
fn a_cancel_that_lost_to_completion_does_not_fence_its_markers() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    let version = acquire(&mut state, "root", "worker", 0, NOW);
    fulfill_run(&mut state, "root", version, NOW + 1);
    let response = cancel(&mut state, "root", "late-cancel", "too_late", NOW + 2);
    assert_eq!(
        response["data"]["cancellation"]["winner"],
        "completed_before_cancel"
    );

    let marker = create_tagged(
        &mut state,
        "root/inflight/0",
        json!({"workflow:marker": "inflight", "workflow:fn": "charge"}),
        NOW + 3,
    );
    assert_eq!(marker["head"]["status"], 200, "{marker}");

    let pin = create_tagged(
        &mut state,
        "root/version/change",
        json!({"workflow:version": "change"}),
        NOW + 3,
    );
    assert_eq!(pin["head"]["status"], 200, "{pin}");
}

#[test]
fn version_markers_are_fenced_by_their_canceled_owner_without_a_parent_tag() {
    for id in ["root/version/change", "root.version.change"] {
        let mut state = OriginState::new(ORIGIN);
        create_run(&mut state, "root", NOW);
        assert_eq!(
            cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
            200
        );

        let response = create_tagged(&mut state, id, json!({"workflow:version": "change"}), NOW);

        assert_eq!(response["head"]["status"], 409, "{id}: {response}");
        assert_eq!(
            response["data"]["code"], "parent_canceled",
            "{id}: {response}"
        );
        assert!(!state.promises.contains_key(id), "{id}: {response}");
    }
}

#[test]
fn inspect_rescans_pending_markers_for_a_canceled_run() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    acquire(&mut state, "root", "worker-a", 0, NOW);
    assert_eq!(
        cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
        200
    );
    insert_pending_marker(&mut state, "root.inflight.0", NOW + 1);

    let inspected = inspect(&mut state, "root", NOW + 2);

    assert_eq!(inspected["head"]["status"], 200, "{inspected}");
    assert_eq!(
        inspected["data"]["reason"]["action"], "reconcile_effect",
        "{inspected}"
    );
    assert_eq!(
        inspected["data"]["reason"]["markerId"], "root.inflight.0",
        "{inspected}"
    );
}

#[test]
fn parentless_children_are_outside_the_cancellation_tree() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    assert_eq!(
        create_tagged(
            &mut state,
            "root/0",
            json!({"workflow:branch": "root", "workflow:target": "nats://workers"}),
            NOW,
        )["head"]["status"],
        200
    );

    assert_eq!(
        cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
        200
    );
    assert_eq!(state.promises["root/0"].state, "pending");
    assert!(!state.cancellations.contains_key("root/0"));

    let late = create_tagged(
        &mut state,
        "root/1",
        json!({"workflow:branch": "root", "workflow:target": "nats://workers"}),
        NOW,
    );
    assert_eq!(late["head"]["status"], 200, "{late}");
    assert_eq!(state.promises["root/1"].state, "pending");
}

#[test]
fn parent_tagged_scope_global_child_is_detached() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    assert_eq!(
        create_child(
            &mut state,
            "root",
            "root/0",
            NOW,
            json!({"workflow:scope": "global"}),
        )["head"]["status"],
        200
    );

    let response = cancel(&mut state, "root", "cancel-1", "stop", NOW);

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(state.promises["root/0"].state, "pending", "{response}");
    assert!(!state.cancellations.contains_key("root/0"), "{response}");
    assert_eq!(
        response["data"]["cancellation"]["detached"][0]["id"], "root/0",
        "{response}"
    );
    assert!(
        response["data"]["cancellation"]["children"]
            .as_array()
            .unwrap()
            .is_empty(),
        "{response}"
    );
}

#[test]
fn parent_tagged_normal_child_without_scope_is_canceled() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    assert_eq!(
        create_child(&mut state, "root", "root/0", NOW, json!({}))["head"]["status"],
        200
    );

    let response = cancel(&mut state, "root", "cancel-1", "stop", NOW);

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(
        state.promises["root/0"].state, "rejected_canceled",
        "{response}"
    );
    assert_eq!(
        response["data"]["cancellation"]["children"][0]["id"], "root/0",
        "{response}"
    );
    assert_eq!(
        response["data"]["cancellation"]["children"][0]["canceled"], true,
        "{response}"
    );
}

#[test]
fn propagation_passes_through_settled_normal_children() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_child(&mut state, "root", "root.0", NOW, json!({}));
    create_child(&mut state, "root.0", "root.0.0", NOW, json!({}));
    create_child(&mut state, "root.0", "root.0.d0", NOW, json!({}));
    let settled = call(
        &mut state,
        "promise.settle",
        json!({"id": "root.0", "state": "resolved", "value": {}}),
        NOW,
    );
    assert_eq!(settled["head"]["status"], 200, "{settled}");

    let response = cancel(&mut state, "root", "cancel-1", "stop", NOW);

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(
        state.promises["root.0.0"].state, "rejected_canceled",
        "{response}"
    );
    assert!(state.cancellations.contains_key("root.0.0"), "{response}");
    assert_eq!(
        state.cancellations["root.0.0"].root_id, "root",
        "{response}"
    );
    assert!(
        response["data"]["cancellation"]["detached"]
            .as_array()
            .unwrap()
            .iter()
            .any(|child| child["id"] == "root.0.d0"),
        "{response}"
    );
}

#[test]
fn detached_markers_do_not_contaminate_root_effect() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_child(
        &mut state,
        "root",
        "root.d0",
        NOW,
        json!({"workflow:scope": "global"}),
    );
    create_tagged(
        &mut state,
        "root.d0.inflight.0",
        json!({"workflow:marker": "inflight", "workflow:fn": "charge"}),
        NOW,
    );

    let response = cancel(&mut state, "root", "cancel-1", "stop", NOW);

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(
        response["data"]["cancellation"]["detached"][0]["id"], "root.d0",
        "{response}"
    );
    assert_eq!(
        response["data"]["cancellation"]["effect"]["certainty"], "none",
        "{response}"
    );
}

#[test]
fn root_effect_includes_parent_tagged_children_outside_its_prefix() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_child(&mut state, "root", "child-a", NOW, json!({}));
    create_tagged(
        &mut state,
        "child-a/inflight/0",
        json!({"workflow:marker": "inflight", "workflow:fn": "charge"}),
        NOW,
    );

    let response = cancel(&mut state, "root", "cancel-1", "stop", NOW);

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(
        response["data"]["cancellation"]["effect"]["certainty"], "unknown",
        "{response}"
    );

    let inspected = inspect(&mut state, "root", NOW);
    assert_eq!(
        inspected["data"]["reason"]["action"], "reconcile_effect",
        "{inspected}"
    );
    assert_eq!(
        inspected["data"]["reason"]["markerId"], "child-a/inflight/0",
        "{inspected}"
    );
}

#[test]
fn losing_cancel_does_not_hide_the_completed_winner_in_inspection() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    let settled = call(
        &mut state,
        "promise.settle",
        json!({"id": "root", "state": "resolved", "value": {}}),
        NOW,
    );
    assert_eq!(settled["head"]["status"], 200, "{settled}");
    create_marker(&mut state, "root", NOW);

    let canceled = cancel(&mut state, "root", "cancel-1", "too_late", NOW);
    assert_eq!(
        canceled["data"]["cancellation"]["winner"], "completed_before_cancel",
        "{canceled}"
    );

    let inspected = inspect(&mut state, "root", NOW);

    assert_eq!(
        inspected["data"]["reason"]["outcome"], "resolved",
        "{inspected}"
    );
    assert_eq!(inspected["data"]["reason"]["action"], "none", "{inspected}");
}

#[test]
fn canceled_parent_does_not_break_an_existing_child_retry() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_child(&mut state, "root", "root.0", NOW, json!({}));
    assert_eq!(
        cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
        200
    );

    let retry = create_child(&mut state, "root", "root.0", NOW + 1, json!({}));

    assert_eq!(retry["head"]["status"], 200, "{retry}");
    assert_eq!(retry["data"]["promise"]["id"], "root.0", "{retry}");
}

#[test]
fn canceled_parent_does_not_break_an_existing_task_create_retry() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    create_child(&mut state, "root", "root.0", NOW, json!({}));
    assert_eq!(
        cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
        200
    );

    let retry = call(
        &mut state,
        "task.create",
        json!({
            "pid": "worker",
            "ttl": 60_000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "retry", "version": VERSION},
                "data": {
                    "id": "root.0",
                    "timeoutAt": TIMEOUT,
                    "param": {},
                    "tags": {
                        "workflow:parent": "root",
                        "workflow:target": "nats://workers",
                        "workflow:fn": "child"
                    }
                }
            }
        }),
        NOW + 1,
    );

    assert_eq!(retry["head"]["status"], 200, "{retry}");
    assert_eq!(retry["data"]["promise"]["id"], "root.0", "{retry}");
    assert_eq!(
        retry["data"]["promise"]["state"], "rejected_canceled",
        "{retry}"
    );
}

#[test]
fn cancel_request_bounds_count_utf8_bytes() {
    let cases = vec![
        (
            "cancelId",
            json!({
                "id": "root",
                "cancelId": "é".repeat(129),
                "reason": {"version": 1, "code": "stop", "detail": ""}
            }),
        ),
        (
            "reason.code",
            json!({
                "id": "root",
                "cancelId": "cancel-1",
                "reason": {"version": 1, "code": "é".repeat(33), "detail": ""}
            }),
        ),
        (
            "reason.detail",
            json!({
                "id": "root",
                "cancelId": "cancel-1",
                "reason": {"version": 1, "code": "stop", "detail": "é".repeat(513)}
            }),
        ),
        (
            "requester",
            json!({
                "id": "root",
                "cancelId": "cancel-1",
                "reason": {"version": 1, "code": "stop", "detail": ""},
                "requester": "é".repeat(129)
            }),
        ),
    ];

    for (field, data) in cases {
        let mut state = OriginState::new(ORIGIN);
        create_run(&mut state, "root", NOW);
        let response = call(&mut state, "cancel.request", data, NOW);
        assert_eq!(
            response["head"]["status"], 400,
            "{field} accepted an over-limit UTF-8 value: {response}"
        );
    }

    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    let accepted = call(
        &mut state,
        "cancel.request",
        json!({
            "id": "root",
            "cancelId": "é".repeat(128),
            "reason": {
                "version": 1,
                "code": "é".repeat(32),
                "detail": "é".repeat(512)
            },
            "requester": "é".repeat(128)
        }),
        NOW,
    );
    assert_eq!(accepted["head"]["status"], 200, "{accepted}");
}

#[test]
fn cancel_evidence_bounds_count_utf8_bytes() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    let version = acquire(&mut state, "root", "worker-a", 0, NOW);
    assert_eq!(
        cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
        200
    );

    let ack = call(
        &mut state,
        "cancel.ack",
        json!({
            "id": "root",
            "pid": "worker-a",
            "version": version,
            "effect": {"certainty": "none", "evidence": "é".repeat(1025)},
            "cleanup": {"outcome": "completed"}
        }),
        NOW,
    );
    assert_eq!(ack["head"]["status"], 400, "{ack}");

    let reconcile = call(
        &mut state,
        "cancel.reconcile",
        json!({
            "id": "root",
            "outcome": "no_effect",
            "evidence": "é".repeat(1025)
        }),
        NOW,
    );
    assert_eq!(reconcile["head"]["status"], 400, "{reconcile}");
}

#[test]
fn cancel_accepts_an_existing_valid_long_run_id() {
    let long_run = "r".repeat(1_025);
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_run(&mut state, &long_run, NOW)["head"]["status"],
        200
    );

    let canceled = cancel(&mut state, &long_run, "cancel-1", "stop", NOW);

    assert_eq!(canceled["head"]["status"], 200, "{canceled}");
}

#[test]
fn cancel_ack_accepts_an_existing_valid_long_lease_pid() {
    let long_pid = "p".repeat(257);
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    let version = acquire(&mut state, "root", &long_pid, 0, NOW);
    assert_eq!(
        cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
        200
    );

    let acknowledged = call(
        &mut state,
        "cancel.ack",
        json!({
            "id": "root",
            "pid": long_pid,
            "version": version,
            "effect": {"certainty": "none"},
            "cleanup": {"outcome": "completed"}
        }),
        NOW,
    );

    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");
}

#[test]
fn only_cancel_request_emits_created_and_digests_are_public() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    let version = acquire(&mut state, "root", "worker-a", 0, NOW);

    let requested = cancel(&mut state, "root", "cancel-1", "stop", NOW);
    assert_eq!(requested["head"]["status"], 200, "{requested}");
    assert_eq!(requested["data"]["created"], true, "{requested}");
    assert!(
        requested["data"]["cancellation"].get("ackDigest").is_none(),
        "{requested}"
    );

    let read = get_cancel(&mut state, "root", NOW);
    assert!(read["data"].get("created").is_none(), "{read}");
    assert!(
        read["data"]["cancellation"].get("ackDigest").is_none(),
        "{read}"
    );

    let acknowledged = call(
        &mut state,
        "cancel.ack",
        json!({
            "id": "root",
            "pid": "worker-a",
            "version": version,
            "effect": {"certainty": "none"},
            "cleanup": {"outcome": "completed"}
        }),
        NOW + 1,
    );
    assert_eq!(acknowledged["head"]["status"], 200, "{acknowledged}");
    assert!(
        acknowledged["data"].get("created").is_none(),
        "{acknowledged}"
    );
    assert_eq!(
        acknowledged["data"]["cancellation"]["ackDigest"]
            .as_str()
            .map(str::len),
        Some(64),
        "{acknowledged}"
    );
    assert!(
        acknowledged["data"]["cancellation"]
            .get("reconcileDigest")
            .is_none(),
        "{acknowledged}"
    );

    let reconciled = call(
        &mut state,
        "cancel.reconcile",
        json!({
            "id": "root",
            "outcome": "no_effect",
            "evidence": "provider has no charge"
        }),
        NOW + 2,
    );
    assert_eq!(reconciled["head"]["status"], 200, "{reconciled}");
    assert!(reconciled["data"].get("created").is_none(), "{reconciled}");
    assert_eq!(
        reconciled["data"]["cancellation"]["reconcileDigest"]
            .as_str()
            .map(str::len),
        Some(64),
        "{reconciled}"
    );
    assert_eq!(
        reconciled["data"]["cancellation"]["ackDigest"],
        acknowledged["data"]["cancellation"]["ackDigest"],
        "{reconciled}"
    );
}

#[test]
fn propagation_terminates_when_parent_tags_form_a_cycle() {
    let mut state = OriginState::new(ORIGIN);
    assert_eq!(
        create_tagged(
            &mut state,
            "loop-a",
            json!({"workflow:parent": "loop-b", "workflow:target": "nats://workers"}),
            NOW,
        )["head"]["status"],
        200
    );
    assert_eq!(
        create_tagged(
            &mut state,
            "loop-b",
            json!({"workflow:parent": "loop-a", "workflow:target": "nats://workers"}),
            NOW,
        )["head"]["status"],
        200
    );

    let response = cancel(&mut state, "loop-a", "cancel-1", "stop", NOW);

    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(state.promises["loop-a"].state, "rejected_canceled");
    assert_eq!(state.promises["loop-b"].state, "rejected_canceled");
}

#[test]
fn reconciliation_ends_the_live_marker_rescan() {
    let mut state = OriginState::new(ORIGIN);
    create_run(&mut state, "root", NOW);
    acquire(&mut state, "root", "worker-a", 0, NOW);
    assert_eq!(
        cancel(&mut state, "root", "cancel-1", "stop", NOW)["head"]["status"],
        200
    );
    insert_pending_marker(&mut state, "root.inflight.0", NOW + 1);
    let reconciled = call(
        &mut state,
        "cancel.reconcile",
        json!({"id": "root", "outcome": "no_effect", "evidence": "provider has no charge"}),
        NOW + 2,
    );
    assert_eq!(reconciled["head"]["status"], 200, "{reconciled}");

    let inspected = inspect(&mut state, "root", NOW + 3);

    assert_eq!(inspected["head"]["status"], 200, "{inspected}");
    assert_ne!(
        inspected["data"]["reason"]["action"], "reconcile_effect",
        "{inspected}"
    );
    assert_eq!(
        inspected["data"]["cancellation"]["effect"]["certainty"], "none",
        "{inspected}"
    );
}
