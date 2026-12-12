//! Acceptance tests for the engine-native durable signal inbox.
//!
//! The ten cases mirror section 7 of the signal inbox design. Each test drives
//! the public dispatch entry point with the same envelopes a caller sends.

use std::sync::{Arc, Barrier, Mutex};

use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, SignalSendData, Value, VERSION};
use durable_nats::signals::handle_signal_send;
use durable_nats::store::OriginState;
use serde_json::{json, Value as Json};

const NOW: i64 = 1_700_000_000_000;
const ORIGIN: &str = "signal-origin";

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

fn payload(data: &str) -> Json {
    json!({ "data": data })
}

fn send_at(
    state: &mut OriginState,
    inbox: &str,
    signal: &str,
    message_id: &str,
    body: Json,
    now: i64,
) -> Json {
    call(
        state,
        "signal.send",
        json!({
            "inbox": inbox,
            "signal": signal,
            "messageId": message_id,
            "payload": body,
        }),
        now,
    )
}

fn send(state: &mut OriginState, inbox: &str, signal: &str, message_id: &str, body: &str) -> Json {
    send_at(state, inbox, signal, message_id, payload(body), NOW)
}

fn send_with(
    state: &mut OriginState,
    inbox: &str,
    signal: &str,
    message_id: &str,
    body: &str,
    extra: Json,
) -> Json {
    let mut data = json!({
        "inbox": inbox,
        "signal": signal,
        "messageId": message_id,
        "payload": payload(body),
    });
    for (key, value) in extra.as_object().unwrap() {
        data[key] = value.clone();
    }
    call(state, "signal.send", data, NOW)
}

fn receive(
    state: &mut OriginState,
    inbox: &str,
    signal: &str,
    generation: Option<u64>,
    cursor: u64,
    now: i64,
) -> Json {
    call(
        state,
        "signal.receive",
        json!({
            "inbox": inbox,
            "signal": signal,
            "generation": generation,
            "cursor": cursor,
        }),
        now,
    )
}

fn bind(state: &mut OriginState, inbox: &str, generation: u64, task_id: &str, now: i64) -> Json {
    call(
        state,
        "signal.bind",
        json!({
            "inbox": inbox,
            "generation": generation,
            "taskId": task_id,
        }),
        now,
    )
}

fn acquire(state: &mut OriginState, task_id: &str, version: i32, now: i64) -> i32 {
    let response = call(
        state,
        "task.acquire",
        json!({"id": task_id, "version": version, "pid": "worker-b", "ttl": 60_000}),
        now,
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    response["data"]["task"]["version"].as_i64().unwrap() as i32
}

#[allow(clippy::too_many_arguments)]
fn receive_with_task(
    state: &mut OriginState,
    inbox: &str,
    signal: &str,
    task_id: &str,
    version: i32,
    generation: u64,
    cursor: u64,
    wait: bool,
    now: i64,
) -> Json {
    call(
        state,
        "signal.receive",
        json!({
            "inbox": inbox,
            "signal": signal,
            "taskId": task_id,
            "version": version,
            "generation": generation,
            "cursor": cursor,
            "wait": wait,
        }),
        now,
    )
}

fn receipt(state: &mut OriginState, inbox: &str, signal: &str, message_id: &str, now: i64) -> Json {
    call(
        state,
        "signal.receipt",
        json!({"inbox": inbox, "signal": signal, "messageId": message_id}),
        now,
    )
}

fn create_task(state: &mut OriginState, task_id: &str, now: i64) -> i32 {
    let response = call(
        state,
        "task.create",
        json!({
            "pid": "worker-a",
            "ttl": 60_000,
            "action": {
                "kind": "promise.create",
                "head": {"corrId": "create", "version": VERSION},
                "data": {
                    "id": task_id,
                    "timeoutAt": now + 3_600_000,
                    "param": {},
                    "tags": {"workflow:target": "nats://workers.test"}
                }
            }
        }),
        now,
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    assert_eq!(response["data"]["task"]["state"], "acquired");
    response["data"]["task"]["version"].as_i64().unwrap() as i32
}

fn fulfill(state: &mut OriginState, task_id: &str, version: i32, now: i64) {
    let response = call(
        state,
        "task.fulfill",
        json!({
            "id": task_id,
            "version": version,
            "action": {
                "kind": "promise.settle",
                "head": {"corrId": "fulfill", "version": VERSION},
                "data": {"id": task_id, "state": "resolved", "value": {}}
            }
        }),
        now,
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
}

fn inbox_json(state: &OriginState, inbox: &str) -> Json {
    serde_json::to_value(&state.inboxes[inbox]).unwrap()
}

#[test]
fn two_distinct_ids_under_one_signal_are_both_delivered_once_in_committed_order() {
    let mut state = OriginState::new(ORIGIN);

    let first = send(&mut state, "inbox-a", "approval", "m-1", "first");
    let second = send(&mut state, "inbox-a", "approval", "m-2", "second");

    assert_eq!(first["head"]["status"], 200, "{first}");
    assert_eq!(second["head"]["status"], 200, "{second}");
    assert_eq!(first["data"]["receipt"]["sequence"], 1);
    assert_eq!(second["data"]["receipt"]["sequence"], 2);

    let one = receive(&mut state, "inbox-a", "approval", Some(1), 0, NOW);
    let two = receive(&mut state, "inbox-a", "approval", Some(1), 1, NOW);

    assert_eq!(one["data"]["message"]["sequence"], 1);
    assert_eq!(one["data"]["message"]["payload"]["data"], "first");
    assert_eq!(one["data"]["message"]["deliveryCount"], 1);
    assert_eq!(two["data"]["message"]["sequence"], 2);
    assert_eq!(two["data"]["message"]["payload"]["data"], "second");
    assert_eq!(two["data"]["message"]["deliveryCount"], 1);
}

#[test]
fn retry_after_a_lost_reply_returns_the_original_receipt_and_delivers_once() {
    let mut state = OriginState::new(ORIGIN);

    let original = send(&mut state, "inbox-b", "approval", "m-1", "payload");
    let retry = send(&mut state, "inbox-b", "approval", "m-1", "payload");

    assert_eq!(original["data"]["receipt"]["sequence"], 1);
    assert_eq!(retry["data"]["receipt"]["sequence"], 1);
    assert_eq!(retry["data"]["duplicate"], true);

    let first_read = receive(&mut state, "inbox-b", "approval", Some(1), 0, NOW);
    let replay = receive(&mut state, "inbox-b", "approval", Some(1), 0, NOW);

    assert_eq!(first_read["data"]["message"]["deliveryCount"], 1);
    assert_eq!(replay["data"]["replay"], true);
    assert_eq!(replay["data"]["message"]["sequence"], 1);
    assert_eq!(replay["data"]["message"]["deliveryCount"], 1);

    let receipt = receipt(&mut state, "inbox-b", "approval", "m-1", NOW);
    assert_eq!(receipt["data"]["receipt"]["state"], "delivered");
    assert_eq!(receipt["data"]["receipt"]["deliveryCount"], 1);
}

#[test]
fn reusing_a_message_id_with_a_different_payload_returns_conflict_and_changes_nothing() {
    let mut state = OriginState::new(ORIGIN);

    let original = send(&mut state, "inbox-c", "approval", "m-1", "first");
    let before = inbox_json(&state, "inbox-c");
    let conflict = send(&mut state, "inbox-c", "approval", "m-1", "different");

    assert_eq!(original["data"]["receipt"]["sequence"], 1);
    assert_eq!(conflict["head"]["status"], 409, "{conflict}");
    assert_eq!(conflict["data"]["code"], "conflict");
    assert_eq!(conflict["data"]["receipt"]["sequence"], 1);
    assert_eq!(
        conflict["data"]["receipt"]["payloadHash"],
        original["data"]["receipt"]["payloadHash"]
    );
    assert_eq!(inbox_json(&state, "inbox-c"), before);

    let delivered = receive(&mut state, "inbox-c", "approval", Some(1), 0, NOW);
    assert_eq!(delivered["data"]["message"]["payload"]["data"], "first");
}

#[test]
fn a_message_sent_before_the_workflow_starts_is_delivered_by_the_first_receive() {
    let mut state = OriginState::new(ORIGIN);

    let accepted = send(&mut state, "inbox-d", "approval", "m-1", "early");
    assert_eq!(accepted["head"]["status"], 200, "{accepted}");
    assert_eq!(accepted["data"]["receipt"]["state"], "accepted");

    let version = create_task(&mut state, "run-d", NOW);
    let delivered = receive_with_task(
        &mut state, "inbox-d", "approval", "run-d", version, 1, 0, false, NOW,
    );

    assert_eq!(delivered["head"]["status"], 200, "{delivered}");
    assert_eq!(delivered["data"]["waiting"], false);
    assert_eq!(delivered["data"]["message"]["payload"]["data"], "early");
    assert_eq!(delivered["data"]["message"]["deliveryCount"], 1);
    assert_eq!(state.tasks["run-d"].state, "acquired");
}

#[test]
fn two_racing_senders_get_distinct_sequences_and_exactly_one_delivery_each() {
    let state = Arc::new(Mutex::new(OriginState::new(ORIGIN)));
    let barrier = Arc::new(Barrier::new(2));
    let mut senders = Vec::new();

    for (message_id, body) in [("m-1", "one"), ("m-2", "two")] {
        let state = Arc::clone(&state);
        let barrier = Arc::clone(&barrier);
        senders.push(std::thread::spawn(move || {
            barrier.wait();
            let mut state = state.lock().unwrap();
            send(&mut state, "inbox-e", "approval", message_id, body)
        }));
    }

    let mut responses: Vec<Json> = senders
        .into_iter()
        .map(|sender| sender.join().unwrap())
        .collect();
    responses.sort_by_key(|response| response["data"]["receipt"]["sequence"].as_u64().unwrap());

    assert_eq!(responses[0]["data"]["receipt"]["sequence"], 1);
    assert_eq!(responses[1]["data"]["receipt"]["sequence"], 2);
    let mut state = Arc::try_unwrap(state).unwrap().into_inner().unwrap();

    let first = receive(&mut state, "inbox-e", "approval", Some(1), 0, NOW);
    let second = receive(&mut state, "inbox-e", "approval", Some(1), 1, NOW);
    assert_eq!(first["data"]["message"]["sequence"], 1);
    assert_eq!(second["data"]["message"]["sequence"], 2);
    assert_eq!(first["data"]["message"]["deliveryCount"], 1);
    assert_eq!(second["data"]["message"]["deliveryCount"], 1);
}

#[test]
fn a_new_message_to_a_finished_workflow_returns_workflow_finished_and_stores_nothing() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "run-f", NOW);

    let bound = receive_with_task(
        &mut state, "inbox-f", "approval", "run-f", version, 1, 0, false, NOW,
    );
    assert_eq!(bound["data"]["waiting"], false);
    send(&mut state, "inbox-f", "approval", "m-1", "before");
    fulfill(&mut state, "run-f", version, NOW);

    // Let the terminal projection compact the delivered payload before
    // measuring what the refused send changes.
    receipt(&mut state, "inbox-f", "approval", "m-1", NOW);

    let messages_before = state.inboxes["inbox-f"].messages.len();
    let dedupe_before = state.inboxes["inbox-f"].dedupe.len();
    let callbacks_before = state.callbacks.clone();

    let refused = send(&mut state, "inbox-f", "approval", "m-2", "after");

    assert_eq!(refused["head"]["status"], 409, "{refused}");
    assert_eq!(refused["data"]["code"], "workflow_finished");
    assert_eq!(state.inboxes["inbox-f"].messages.len(), messages_before);
    assert_eq!(state.inboxes["inbox-f"].dedupe.len(), dedupe_before);
    assert_eq!(state.callbacks, callbacks_before);
}

#[test]
fn a_send_after_the_deadline_is_expired_and_queued_expiry_is_visible_on_the_receipt() {
    let mut state = OriginState::new(ORIGIN);

    let late = send_with(
        &mut state,
        "inbox-g",
        "approval",
        "m-late",
        "late",
        json!({"timeoutAt": NOW - 1}),
    );
    assert_eq!(late["head"]["status"], 410, "{late}");
    assert_eq!(late["data"]["code"], "expired");
    assert!(!state.inboxes.contains_key("inbox-g"));

    let accepted = send_with(
        &mut state,
        "inbox-g",
        "approval",
        "m-queued",
        "queued",
        json!({"timeoutAt": NOW + 1_000}),
    );
    assert_eq!(accepted["head"]["status"], 200, "{accepted}");
    assert_eq!(
        receipt(&mut state, "inbox-g", "approval", "m-queued", NOW)["data"]["receipt"]["state"],
        "accepted"
    );

    let expired = receipt(&mut state, "inbox-g", "approval", "m-queued", NOW + 1_001);
    assert_eq!(expired["data"]["receipt"]["state"], "expired");
    assert_eq!(expired["data"]["receipt"]["deliveryCount"], 0);

    let skipped = receive(&mut state, "inbox-g", "approval", Some(1), 0, NOW + 1_002);
    assert!(skipped["data"]["message"].is_null(), "{skipped}");

    let next = send(&mut state, "inbox-g", "approval", "m-next", "next");
    assert_eq!(next["data"]["receipt"]["sequence"], 2);
    let delivered = receive(&mut state, "inbox-g", "approval", Some(1), 0, NOW + 1_003);
    assert_eq!(delivered["data"]["message"]["payload"]["data"], "next");
    assert_eq!(delivered["data"]["message"]["sequence"], 2);
}

#[test]
fn a_full_inbox_returns_inbox_full_without_consuming_a_sequence_and_recovers_after_consume() {
    let mut state = OriginState::new(ORIGIN);

    let accepted = send_with(
        &mut state,
        "inbox-h",
        "approval",
        "m-1",
        "one",
        json!({"inboxCapacity": 1, "signalCapacity": 1}),
    );
    assert_eq!(accepted["head"]["status"], 200, "{accepted}");
    assert_eq!(accepted["data"]["receipt"]["sequence"], 1);

    let before = inbox_json(&state, "inbox-h");
    let full = send(&mut state, "inbox-h", "approval", "m-2", "two");
    assert_eq!(full["head"]["status"], 429, "{full}");
    assert_eq!(full["data"]["code"], "inbox_full");
    assert_eq!(full["data"]["retryable"], true);
    assert_eq!(inbox_json(&state, "inbox-h"), before);

    let delivered = receive(&mut state, "inbox-h", "approval", Some(1), 0, NOW);
    assert_eq!(delivered["data"]["message"]["payload"]["data"], "one");

    let retry = send(&mut state, "inbox-h", "approval", "m-2", "two");
    assert_eq!(retry["head"]["status"], 200, "{retry}");
    assert_eq!(retry["data"]["receipt"]["sequence"], 2);
}

#[test]
fn per_signal_capacity_bounds_one_signal_without_blocking_another() {
    let mut state = OriginState::new(ORIGIN);

    let first = send_with(
        &mut state,
        "inbox-h2",
        "approval",
        "m-1",
        "one",
        json!({"inboxCapacity": 4, "signalCapacity": 1}),
    );
    assert_eq!(first["head"]["status"], 200, "{first}");

    let other_signal = send(&mut state, "inbox-h2", "rejection", "m-2", "two");
    assert_eq!(other_signal["head"]["status"], 200, "{other_signal}");

    let full = send(&mut state, "inbox-h2", "approval", "m-3", "three");
    assert_eq!(full["head"]["status"], 429, "{full}");
    assert_eq!(full["data"]["code"], "inbox_full");
}

#[test]
fn an_unconsumed_message_crosses_rollover_once_and_an_old_generation_send_is_rejected() {
    let mut state = OriginState::new(ORIGIN);
    let version_one = create_task(&mut state, "run-i-1", NOW);
    let version_two = create_task(&mut state, "run-i-2", NOW);

    let bound = receive_with_task(
        &mut state,
        "inbox-i",
        "approval",
        "run-i-1",
        version_one,
        1,
        0,
        false,
        NOW,
    );
    assert_eq!(bound["data"]["activeGeneration"], 1);
    let accepted = send(&mut state, "inbox-i", "approval", "m-1", "carried");
    assert_eq!(accepted["data"]["receipt"]["sequence"], 1);

    let carried = receive_with_task(
        &mut state,
        "inbox-i",
        "approval",
        "run-i-2",
        version_two,
        2,
        0,
        false,
        NOW,
    );
    assert_eq!(carried["data"]["activeGeneration"], 2, "{carried}");
    assert_eq!(carried["data"]["message"]["payload"]["data"], "carried");
    assert_eq!(carried["data"]["message"]["deliveryCount"], 1);

    let replay = receive_with_task(
        &mut state,
        "inbox-i",
        "approval",
        "run-i-2",
        version_two,
        2,
        0,
        false,
        NOW,
    );
    assert_eq!(replay["data"]["replay"], true);
    assert_eq!(replay["data"]["message"]["deliveryCount"], 1);

    let old_generation = send_with(
        &mut state,
        "inbox-i",
        "approval",
        "m-2",
        "old",
        json!({"generation": 1}),
    );
    assert_eq!(old_generation["head"]["status"], 409, "{old_generation}");
    assert_eq!(old_generation["data"]["code"], "generation_closed");
    assert_eq!(old_generation["data"]["activeGeneration"], 2);

    let next = send(&mut state, "inbox-i", "approval", "m-3", "new");
    assert_eq!(next["data"]["receipt"]["sequence"], 2);
}

#[test]
fn a_delivered_message_retried_after_rollovers_returns_its_original_receipt_after_compaction() {
    let mut state = OriginState::new(ORIGIN);
    let version_one = create_task(&mut state, "run-j-1", NOW);
    let version_two = create_task(&mut state, "run-j-2", NOW);
    let version_three = create_task(&mut state, "run-j-3", NOW);

    receive_with_task(
        &mut state,
        "inbox-j",
        "approval",
        "run-j-1",
        version_one,
        1,
        0,
        false,
        NOW,
    );
    let accepted = send(&mut state, "inbox-j", "approval", "m-1", "once");
    assert_eq!(accepted["data"]["receipt"]["sequence"], 1);
    let delivered = receive_with_task(
        &mut state,
        "inbox-j",
        "approval",
        "run-j-1",
        version_one,
        1,
        0,
        false,
        NOW,
    );
    assert_eq!(delivered["data"]["message"]["deliveryCount"], 1);

    receive_with_task(
        &mut state,
        "inbox-j",
        "approval",
        "run-j-2",
        version_two,
        2,
        0,
        false,
        NOW,
    );
    receive_with_task(
        &mut state,
        "inbox-j",
        "approval",
        "run-j-3",
        version_three,
        3,
        0,
        false,
        NOW,
    );

    let retry = send(&mut state, "inbox-j", "approval", "m-1", "once");
    assert_eq!(retry["data"]["duplicate"], true, "{retry}");
    assert_eq!(retry["data"]["receipt"]["sequence"], 1);
    assert_eq!(retry["data"]["receipt"]["deliveryCount"], 1);
    assert_eq!(retry["data"]["activeGeneration"], 3);

    fulfill(&mut state, "run-j-3", version_three, NOW);

    let compacted = send(&mut state, "inbox-j", "approval", "m-1", "once");
    assert_eq!(compacted["head"]["status"], 200, "{compacted}");
    assert_eq!(compacted["data"]["duplicate"], true);
    assert_eq!(compacted["data"]["receipt"]["sequence"], 1);
    assert_eq!(compacted["data"]["receipt"]["state"], "delivered");
    assert_eq!(compacted["data"]["receipt"]["deliveryCount"], 1);
    assert_eq!(compacted["data"]["activeGeneration"], 3);
    assert!(state.inboxes["inbox-j"].messages.is_empty());
    assert_eq!(state.inboxes["inbox-j"].dedupe.len(), 1);

    let receipt = receipt(&mut state, "inbox-j", "approval", "m-1", NOW);
    assert_eq!(receipt["data"]["receipt"]["sequence"], 1);
    assert_eq!(receipt["data"]["receipt"]["state"], "delivered");
    assert_eq!(receipt["data"]["receipt"]["deliveryCount"], 1);
}

#[test]
fn receive_wait_suspends_the_task_and_a_send_wakes_it() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "run-k", NOW);

    let waiting = receive_with_task(
        &mut state, "inbox-k", "approval", "run-k", version, 1, 0, true, NOW,
    );
    assert_eq!(waiting["data"]["waiting"], true, "{waiting}");
    assert_eq!(state.tasks["run-k"].state, "suspended");
    assert_eq!(state.inboxes["inbox-k"].waiters.len(), 1);

    send(&mut state, "inbox-k", "approval", "m-1", "wake");

    assert_eq!(state.tasks["run-k"].state, "pending");
    assert!(state.inboxes["inbox-k"].waiters.is_empty());
    assert!(state
        .messages
        .iter()
        .any(|message| message.key == "execute:run-k"));

    let acquired = call(
        &mut state,
        "task.acquire",
        json!({"id": "run-k", "version": version, "pid": "worker-b", "ttl": 60_000}),
        NOW,
    );
    assert_eq!(acquired["head"]["status"], 200, "{acquired}");
    let next_version = acquired["data"]["task"]["version"].as_i64().unwrap() as i32;
    let delivered = receive_with_task(
        &mut state,
        "inbox-k",
        "approval",
        "run-k",
        next_version,
        1,
        0,
        false,
        NOW,
    );
    assert_eq!(delivered["data"]["message"]["payload"]["data"], "wake");
}

#[test]
fn engine_info_advertises_the_signal_inbox_capability() {
    assert!(durable_nats::engine::ENGINE_CAPABILITIES
        .contains(&durable_nats::engine::SIGNAL_INBOX_CAPABILITY));
    assert_eq!(
        durable_nats::engine::SIGNAL_INBOX_CAPABILITY,
        "signal.inbox.v1"
    );
}

#[test]
fn signal_payloads_use_the_existing_value_shape() {
    let mut state = OriginState::new(ORIGIN);
    let response = call(
        &mut state,
        "signal.send",
        json!({
            "inbox": "inbox-l",
            "signal": "approval",
            "messageId": "m-1",
            "payload": {"headers": {"content-type": "text/plain"}, "data": "aGVsbG8="}
        }),
        NOW,
    );
    assert_eq!(response["head"]["status"], 200, "{response}");
    let delivered = receive(&mut state, "inbox-l", "approval", Some(1), 0, NOW);
    assert_eq!(
        delivered["data"]["message"]["payload"]["headers"]["content-type"],
        "text/plain"
    );
    assert_eq!(delivered["data"]["message"]["payload"]["data"], "aGVsbG8=");
    let value: Value = serde_json::from_value(delivered["data"]["message"]["payload"].clone())
        .expect("payload remains a Value");
    assert_eq!(value.data.as_deref(), Some("aGVsbG8="));
}

#[test]
fn payload_hash_is_stable_when_header_insertion_order_changes() {
    let mut state = OriginState::new(ORIGIN);
    // Each HashMap has its own random seed, so enough keys make it near
    // certain that the two maps iterate in different orders.
    let entries: Vec<(String, String)> = (0..32)
        .map(|index| (format!("header-{index}"), format!("value-{index}")))
        .collect();
    let first_headers: std::collections::HashMap<_, _> = entries.iter().cloned().collect();
    let second_headers: std::collections::HashMap<_, _> = entries.iter().rev().cloned().collect();
    assert_ne!(
        first_headers.iter().collect::<Vec<_>>(),
        second_headers.iter().collect::<Vec<_>>(),
        "both maps iterate in the same order, so this run cannot prove the hash sorts headers"
    );

    let send = |state: &mut OriginState, headers| {
        let data = SignalSendData {
            inbox: "inbox-m".to_owned(),
            signal: "approval".to_owned(),
            message_id: "m-1".to_owned(),
            payload: Value {
                headers: Some(headers),
                data: Some("same".to_owned()),
            },
            timeout_at: None,
            generation: None,
            inbox_capacity: None,
            signal_capacity: None,
        };
        let response = handle_signal_send(state, &head(), &data, NOW);
        serde_json::from_slice::<Json>(&response).unwrap()
    };

    let first = send(&mut state, first_headers);
    let retry = send(&mut state, second_headers);

    assert_eq!(first["head"]["status"], 200, "{first}");
    assert_eq!(retry["head"]["status"], 200, "{retry}");
    assert_eq!(retry["data"]["duplicate"], true, "{retry}");
    assert_eq!(
        retry["data"]["receipt"]["payloadHash"],
        first["data"]["receipt"]["payloadHash"]
    );
}

#[test]
fn accepted_message_expiry_is_projected_after_terminal_compaction() {
    let mut state = OriginState::new(ORIGIN);
    let accepted = send_with(
        &mut state,
        "inbox-n",
        "approval",
        "m-1",
        "queued",
        json!({"timeoutAt": NOW + 1_000}),
    );
    assert_eq!(accepted["head"]["status"], 200, "{accepted}");

    let closed = call(&mut state, "signal.close", json!({"inbox": "inbox-n"}), NOW);
    assert_eq!(closed["head"]["status"], 200, "{closed}");
    assert!(state.inboxes["inbox-n"].messages.is_empty());

    let expired = receipt(&mut state, "inbox-n", "approval", "m-1", NOW + 1_001);
    assert_eq!(expired["data"]["receipt"]["state"], "expired", "{expired}");
    assert_eq!(expired["data"]["receipt"]["deliveryCount"], 0);
    assert_eq!(state.inboxes["inbox-n"].dedupe.len(), 1);
}

#[test]
fn a_waiting_receive_requires_a_task_and_version() {
    let mut state = OriginState::new(ORIGIN);
    let response = call(
        &mut state,
        "signal.receive",
        json!({"inbox": "inbox-o", "signal": "approval", "wait": true}),
        NOW,
    );
    assert_eq!(response["head"]["status"], 400, "{response}");
    assert!(!state.inboxes.contains_key("inbox-o"));
}

#[test]
fn predecessor_bind_hands_off_the_carried_message_to_the_successor() {
    let mut state = OriginState::new(ORIGIN);
    let version_one = create_task(&mut state, "run-p1", NOW);
    let version_two = create_task(&mut state, "run-p2", NOW);

    let bound = receive_with_task(
        &mut state,
        "inbox-p",
        "approval",
        "run-p1",
        version_one,
        1,
        0,
        false,
        NOW,
    );
    assert_eq!(bound["data"]["activeGeneration"], 1, "{bound}");
    let accepted = send(&mut state, "inbox-p", "approval", "m-1", "carried");
    assert_eq!(accepted["data"]["receipt"]["sequence"], 1, "{accepted}");

    let handed_off = bind(&mut state, "inbox-p", 2, "run-p2", NOW);
    assert_eq!(handed_off["head"]["status"], 200, "{handed_off}");
    assert_eq!(handed_off["data"]["inbox"], "inbox-p", "{handed_off}");
    assert_eq!(handed_off["data"]["activeGeneration"], 2, "{handed_off}");
    assert_eq!(handed_off["data"]["taskId"], "run-p2", "{handed_off}");

    fulfill(&mut state, "run-p1", version_one, NOW);
    let read = receipt(&mut state, "inbox-p", "approval", "m-1", NOW);
    assert_eq!(read["head"]["status"], 200, "{read}");
    assert_eq!(state.inboxes["inbox-p"].state, "open");

    let delivered = receive_with_task(
        &mut state,
        "inbox-p",
        "approval",
        "run-p2",
        version_two,
        2,
        0,
        false,
        NOW,
    );
    assert_eq!(delivered["data"]["activeGeneration"], 2, "{delivered}");
    assert_eq!(delivered["data"]["message"]["payload"]["data"], "carried");
    assert_eq!(delivered["data"]["message"]["deliveryCount"], 1);
    assert_eq!(delivered["data"]["replay"], false, "{delivered}");

    let replay = receive_with_task(
        &mut state,
        "inbox-p",
        "approval",
        "run-p2",
        version_two,
        2,
        0,
        false,
        NOW,
    );
    assert_eq!(replay["data"]["replay"], true, "{replay}");
    assert_eq!(replay["data"]["message"]["deliveryCount"], 1, "{replay}");
}

#[test]
fn settling_without_bind_makes_the_successor_receive_workflow_finished() {
    let mut state = OriginState::new(ORIGIN);
    let version_one = create_task(&mut state, "run-q1", NOW);
    let version_two = create_task(&mut state, "run-q2", NOW);

    receive_with_task(
        &mut state,
        "inbox-q",
        "approval",
        "run-q1",
        version_one,
        1,
        0,
        false,
        NOW,
    );
    send(&mut state, "inbox-q", "approval", "m-1", "queued");
    fulfill(&mut state, "run-q1", version_one, NOW);

    let read = receipt(&mut state, "inbox-q", "approval", "m-1", NOW);
    assert_eq!(read["head"]["status"], 200, "{read}");
    assert_eq!(state.inboxes["inbox-q"].state, "terminal");

    let successor = receive_with_task(
        &mut state,
        "inbox-q",
        "approval",
        "run-q2",
        version_two,
        2,
        0,
        false,
        NOW,
    );
    assert_eq!(successor["head"]["status"], 409, "{successor}");
    assert_eq!(
        successor["data"]["code"], "workflow_finished",
        "{successor}"
    );
    assert_eq!(successor["data"]["activeGeneration"], 1, "{successor}");
}

#[test]
fn bind_rules_enforce_generation_ownership_and_leave_consumption_untouched() {
    let mut state = OriginState::new(ORIGIN);

    let bound = bind(&mut state, "inbox-r", 2, "task-b", NOW);
    assert_eq!(bound["head"]["status"], 200, "{bound}");
    assert_eq!(bound["data"]["activeGeneration"], 2, "{bound}");

    let older = bind(&mut state, "inbox-r", 1, "task-a", NOW);
    assert_eq!(older["head"]["status"], 409, "{older}");
    assert_eq!(older["data"]["code"], "generation_closed", "{older}");
    assert_eq!(older["data"]["activeGeneration"], 2, "{older}");

    let same = bind(&mut state, "inbox-r", 2, "task-b", NOW);
    assert_eq!(same["head"]["status"], 200, "{same}");
    assert_eq!(same["data"]["activeGeneration"], 2, "{same}");
    assert_eq!(same["data"]["taskId"], "task-b", "{same}");

    let conflict = bind(&mut state, "inbox-r", 2, "task-c", NOW);
    assert_eq!(conflict["head"]["status"], 409, "{conflict}");
    assert_eq!(conflict["data"]["code"], "conflict", "{conflict}");

    assert!(!state.inboxes["inbox-r"]
        .next_sequence
        .contains_key("approval"));
    assert!(state.inboxes["inbox-r"].receive_cursor.is_empty());
    assert!(state.inboxes["inbox-r"].messages.is_empty());

    let accepted = send(&mut state, "inbox-r", "approval", "m-1", "one");
    assert_eq!(accepted["data"]["receipt"]["sequence"], 1, "{accepted}");
    let newer = bind(&mut state, "inbox-r", 3, "task-d", NOW);
    assert_eq!(newer["head"]["status"], 200, "{newer}");
    let delivered = receive(&mut state, "inbox-r", "approval", Some(3), 0, NOW);
    assert_eq!(delivered["data"]["message"]["sequence"], 1, "{delivered}");
    assert_eq!(delivered["data"]["activeGeneration"], 3, "{delivered}");

    let closed = call(&mut state, "signal.close", json!({"inbox": "inbox-r"}), NOW);
    assert_eq!(closed["head"]["status"], 200, "{closed}");
    let terminal = bind(&mut state, "inbox-r", 4, "task-e", NOW);
    assert_eq!(terminal["head"]["status"], 409, "{terminal}");
    assert_eq!(terminal["data"]["code"], "workflow_finished", "{terminal}");
}

#[test]
fn close_wakes_a_waiting_task_and_its_next_receive_returns_workflow_finished() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "run-s", NOW);
    let waiting = receive_with_task(
        &mut state, "inbox-s", "approval", "run-s", version, 1, 0, true, NOW,
    );
    assert_eq!(waiting["data"]["waiting"], true, "{waiting}");
    assert_eq!(state.tasks["run-s"].state, "suspended");

    let closed = call(&mut state, "signal.close", json!({"inbox": "inbox-s"}), NOW);
    assert_eq!(closed["head"]["status"], 200, "{closed}");
    assert_eq!(state.tasks["run-s"].state, "pending");
    assert!(state.inboxes["inbox-s"].waiters.is_empty());
    assert!(state
        .messages
        .iter()
        .any(|message| message.key == "execute:run-s"));

    let next_version = acquire(&mut state, "run-s", version, NOW);
    let next = receive_with_task(
        &mut state,
        "inbox-s",
        "approval",
        "run-s",
        next_version,
        1,
        0,
        false,
        NOW,
    );
    assert_eq!(next["head"]["status"], 409, "{next}");
    assert_eq!(next["data"]["code"], "workflow_finished", "{next}");
}

#[test]
fn rollover_wakes_an_old_generation_waiter_for_receive_and_bind() {
    let mut state = OriginState::new(ORIGIN);
    let version_one = create_task(&mut state, "run-t1", NOW);
    let version_two = create_task(&mut state, "run-t2", NOW);
    let waiting = receive_with_task(
        &mut state,
        "inbox-t1",
        "approval",
        "run-t1",
        version_one,
        1,
        0,
        true,
        NOW,
    );
    assert_eq!(waiting["data"]["waiting"], true, "{waiting}");

    let rolled = receive_with_task(
        &mut state,
        "inbox-t1",
        "approval",
        "run-t2",
        version_two,
        2,
        0,
        false,
        NOW,
    );
    assert_eq!(rolled["data"]["activeGeneration"], 2, "{rolled}");
    assert_eq!(state.tasks["run-t1"].state, "pending");

    let next_version = acquire(&mut state, "run-t1", version_one, NOW);
    let old = receive_with_task(
        &mut state,
        "inbox-t1",
        "approval",
        "run-t1",
        next_version,
        1,
        0,
        false,
        NOW,
    );
    assert_eq!(old["head"]["status"], 409, "{old}");
    assert_eq!(old["data"]["code"], "generation_closed", "{old}");
    assert_eq!(old["data"]["activeGeneration"], 2, "{old}");

    let mut state = OriginState::new(ORIGIN);
    let version_one = create_task(&mut state, "run-t3", NOW);
    let _version_two = create_task(&mut state, "run-t4", NOW);
    let waiting = receive_with_task(
        &mut state,
        "inbox-t2",
        "approval",
        "run-t3",
        version_one,
        1,
        0,
        true,
        NOW,
    );
    assert_eq!(waiting["data"]["waiting"], true, "{waiting}");

    let bound = bind(&mut state, "inbox-t2", 2, "run-t4", NOW);
    assert_eq!(bound["head"]["status"], 200, "{bound}");
    assert_eq!(state.tasks["run-t3"].state, "pending");

    let next_version = acquire(&mut state, "run-t3", version_one, NOW);
    let old = receive_with_task(
        &mut state,
        "inbox-t2",
        "approval",
        "run-t3",
        next_version,
        1,
        0,
        false,
        NOW,
    );
    assert_eq!(old["head"]["status"], 409, "{old}");
    assert_eq!(old["data"]["code"], "generation_closed", "{old}");
    assert_eq!(old["data"]["activeGeneration"], 2, "{old}");
}

#[test]
fn receive_activating_a_newer_generation_without_task_id_returns_bad_request() {
    let mut state = OriginState::new(ORIGIN);
    let initial = receive(&mut state, "inbox-u", "approval", Some(1), 0, NOW);
    assert_eq!(initial["head"]["status"], 200, "{initial}");

    let rejected = call(
        &mut state,
        "signal.receive",
        json!({"inbox": "inbox-u", "signal": "approval", "generation": 2, "cursor": 0}),
        NOW,
    );
    assert_eq!(rejected["head"]["status"], 400, "{rejected}");
    assert_eq!(state.inboxes["inbox-u"].active_generation, 1);
    assert!(state.inboxes["inbox-u"].generation_task.is_none());
}

#[test]
fn refresh_skips_terminal_inboxes_while_receipt_reads_project_expiry() {
    let mut state = OriginState::new(ORIGIN);
    let accepted = send_with(
        &mut state,
        "inbox-v",
        "approval",
        "m-1",
        "queued",
        json!({"timeoutAt": NOW + 1_000}),
    );
    assert_eq!(accepted["head"]["status"], 200, "{accepted}");
    let closed = call(&mut state, "signal.close", json!({"inbox": "inbox-v"}), NOW);
    assert_eq!(closed["head"]["status"], 200, "{closed}");

    let key = durable_nats::signals::message_key("approval", "m-1");
    assert_eq!(state.inboxes["inbox-v"].dedupe[&key].state, "accepted");

    let expired = receipt(&mut state, "inbox-v", "approval", "m-1", NOW + 1_001);
    assert_eq!(expired["data"]["receipt"]["state"], "expired", "{expired}");
    assert_eq!(expired["data"]["receipt"]["deliveryCount"], 0, "{expired}");
    assert_eq!(state.inboxes["inbox-v"].dedupe[&key].state, "accepted");

    let duplicate = call(
        &mut state,
        "signal.send",
        json!({
            "inbox": "inbox-v",
            "signal": "approval",
            "messageId": "m-1",
            "payload": payload("queued"),
            "timeoutAt": NOW + 1_000,
        }),
        NOW + 1_001,
    );
    assert_eq!(duplicate["head"]["status"], 200, "{duplicate}");
    assert_eq!(duplicate["data"]["duplicate"], true, "{duplicate}");
    assert_eq!(
        duplicate["data"]["receipt"]["state"], "expired",
        "{duplicate}"
    );
    assert_eq!(state.inboxes["inbox-v"].dedupe[&key].state, "accepted");
}

#[test]
fn inbox_capacity_bounds_all_signals_together() {
    let mut state = OriginState::new(ORIGIN);
    let first = send_with(
        &mut state,
        "inbox-w",
        "approval",
        "m-1",
        "one",
        json!({"inboxCapacity": 2, "signalCapacity": 4}),
    );
    assert_eq!(first["head"]["status"], 200, "{first}");
    let second = send(&mut state, "inbox-w", "rejection", "m-2", "two");
    assert_eq!(second["head"]["status"], 200, "{second}");

    let full = send(&mut state, "inbox-w", "comment", "m-3", "three");
    assert_eq!(full["head"]["status"], 429, "{full}");
    assert_eq!(full["data"]["code"], "inbox_full", "{full}");
}

#[test]
fn an_expired_message_releases_its_capacity() {
    let mut state = OriginState::new(ORIGIN);
    let accepted = send_with(
        &mut state,
        "inbox-x",
        "approval",
        "m-1",
        "short-lived",
        json!({"inboxCapacity": 1, "signalCapacity": 1, "timeoutAt": NOW + 1_000}),
    );
    assert_eq!(accepted["head"]["status"], 200, "{accepted}");

    let full = send(&mut state, "inbox-x", "approval", "m-2", "next");
    assert_eq!(full["head"]["status"], 429, "{full}");

    let after_expiry = send_at(
        &mut state,
        "inbox-x",
        "approval",
        "m-2",
        payload("next"),
        NOW + 1_001,
    );
    assert_eq!(after_expiry["head"]["status"], 200, "{after_expiry}");
    assert_eq!(state.inboxes["inbox-x"].queued, 1);
}

#[test]
fn settling_the_bound_root_wakes_a_waiter_from_another_task() {
    let mut state = OriginState::new(ORIGIN);
    let owner_version = create_task(&mut state, "run-y", NOW);
    let bound = bind(&mut state, "inbox-y", 1, "run-y", NOW);
    assert_eq!(bound["head"]["status"], 200, "{bound}");

    let waiter_version = create_task(&mut state, "waiter-y", NOW);
    let waiting = receive_with_task(
        &mut state,
        "inbox-y",
        "approval",
        "waiter-y",
        waiter_version,
        1,
        0,
        true,
        NOW,
    );
    assert_eq!(waiting["data"]["waiting"], true, "{waiting}");
    assert_eq!(state.tasks["waiter-y"].state, "suspended");

    fulfill(&mut state, "run-y", owner_version, NOW);
    // Terminal projection runs at the start of the next dispatch.
    receipt(&mut state, "inbox-y", "approval", "absent", NOW);

    assert_eq!(state.inboxes["inbox-y"].state, "terminal");
    assert_eq!(state.tasks["waiter-y"].state, "pending");
    assert!(state.inboxes["inbox-y"].waiters.is_empty());

    let next_version = acquire(&mut state, "waiter-y", waiter_version, NOW);
    let next = receive_with_task(
        &mut state,
        "inbox-y",
        "approval",
        "waiter-y",
        next_version,
        1,
        0,
        false,
        NOW,
    );
    assert_eq!(next["head"]["status"], 409, "{next}");
    assert_eq!(next["data"]["code"], "workflow_finished", "{next}");
}

#[test]
fn bind_claims_an_active_generation_that_no_task_owns_yet() {
    let mut state = OriginState::new(ORIGIN);
    let early = send_with(
        &mut state,
        "inbox-z",
        "approval",
        "m-1",
        "early",
        json!({"generation": 1}),
    );
    assert_eq!(early["head"]["status"], 200, "{early}");
    assert!(state.inboxes["inbox-z"].generation_task.is_none());

    let bound = bind(&mut state, "inbox-z", 1, "run-z", NOW);
    assert_eq!(bound["head"]["status"], 200, "{bound}");
    assert_eq!(
        state.inboxes["inbox-z"].generation_task.as_deref(),
        Some("run-z")
    );

    let other = bind(&mut state, "inbox-z", 1, "other-z", NOW);
    assert_eq!(other["head"]["status"], 409, "{other}");
    assert_eq!(other["data"]["code"], "conflict", "{other}");
}

#[test]
fn a_send_wakes_only_waiters_for_its_signal() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "run-aa", NOW);
    let waiting = receive_with_task(
        &mut state, "inbox-aa", "approval", "run-aa", version, 1, 0, true, NOW,
    );
    assert_eq!(waiting["data"]["waiting"], true, "{waiting}");

    let other = send(&mut state, "inbox-aa", "rejection", "m-1", "other");
    assert_eq!(other["head"]["status"], 200, "{other}");
    assert_eq!(state.tasks["run-aa"].state, "suspended");
    assert_eq!(state.inboxes["inbox-aa"].waiters.len(), 1);

    let matching = send(&mut state, "inbox-aa", "approval", "m-2", "match");
    assert_eq!(matching["head"]["status"], 200, "{matching}");
    assert_eq!(state.tasks["run-aa"].state, "pending");
    assert!(state.inboxes["inbox-aa"].waiters.is_empty());
}

#[test]
fn a_waiting_receive_with_a_stale_version_is_refused() {
    let mut state = OriginState::new(ORIGIN);
    let version = create_task(&mut state, "run-ab", NOW);
    let stale = receive_with_task(
        &mut state,
        "inbox-ab",
        "approval",
        "run-ab",
        version + 1,
        1,
        0,
        true,
        NOW,
    );
    assert_eq!(stale["head"]["status"], 409, "{stale}");
    assert_eq!(state.tasks["run-ab"].state, "acquired");
    assert!(state
        .inboxes
        .get("inbox-ab")
        .is_none_or(|inbox| inbox.waiters.is_empty()));
}
