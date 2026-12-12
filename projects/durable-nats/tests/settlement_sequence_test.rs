//! Settlement sequence assignment, ordering, compatibility and exposure.

use durable_nats::connectrpc::stored_promise_to_proto;
use durable_nats::engine::{
    ENGINE_CAPABILITIES, PROMISE_SETTLEMENT_SEQUENCE_CAPABILITY, TASK_ATTEMPT_CAPABILITY,
};
use durable_nats::promises::{
    apply_promise_create, apply_promise_settle, apply_timeouts, settle_promise,
};
use durable_nats::protocol::{PromiseCreateData, PromiseSettleData, Tags, Value};
use durable_nats::store::{OriginState, StoredPromise};
use serde_json::Value as JsonValue;

fn create_data(id: &str, timeout_at: i64) -> PromiseCreateData {
    PromiseCreateData {
        id: id.to_owned(),
        timeout_at: Some(timeout_at),
        param: Value::default(),
        tags: Tags(std::collections::HashMap::new()),
    }
}

fn settle_data(id: &str, state: &str) -> PromiseSettleData {
    PromiseSettleData {
        id: id.to_owned(),
        state: state.to_owned(),
        value: Value::default(),
    }
}

fn create(state: &mut OriginState, id: &str, timeout_at: i64, now: i64) {
    apply_promise_create(state, &create_data(id, timeout_at), now, now);
}

fn json_u64(value: &JsonValue) -> u64 {
    if let Some(n) = value.as_u64() {
        return n;
    }
    value.as_str().unwrap().parse().unwrap()
}

#[test]
fn settlement_sequence_increases_in_settlement_order() {
    let mut state = OriginState::new("origin-a");
    create(&mut state, "p1", 10_000, 1_000);
    create(&mut state, "p2", 10_000, 1_000);

    apply_promise_settle(&mut state, &settle_data("p1", "resolved"), 2_000);
    apply_promise_settle(&mut state, &settle_data("p2", "rejected"), 3_000);

    assert_eq!(state.promises["p1"].settlement_seq, Some(1));
    assert_eq!(state.promises["p2"].settlement_seq, Some(2));
    assert_eq!(state.last_settlement_seq, 2);
}

#[test]
fn settlement_sequence_is_per_origin() {
    let mut first = OriginState::new("origin-a");
    let mut second = OriginState::new("origin-b");
    create(&mut first, "p1", 10_000, 1_000);
    create(&mut second, "p2", 10_000, 1_000);

    apply_promise_settle(&mut first, &settle_data("p1", "resolved"), 2_000);
    apply_promise_settle(&mut second, &settle_data("p2", "resolved"), 2_000);

    assert_eq!(first.promises["p1"].settlement_seq, Some(1));
    assert_eq!(second.promises["p2"].settlement_seq, Some(1));
}

#[test]
fn settlement_sequence_does_not_order_across_origins() {
    let mut early = OriginState::new("origin-a");
    let mut late = OriginState::new("origin-b");
    create(&mut early, "early", 10_000, 1_000);
    create(&mut late, "late", 10_000, 1_000);

    apply_promise_settle(&mut early, &settle_data("early", "resolved"), 2_000);
    apply_promise_settle(&mut late, &settle_data("late", "resolved"), 9_000);

    assert_eq!(early.promises["early"].settlement_seq, Some(1));
    assert_eq!(late.promises["late"].settlement_seq, Some(1));
}

#[test]
fn immediately_timed_out_create_gets_a_settlement_sequence() {
    let mut state = OriginState::new("origin-a");
    create(&mut state, "expired", 100, 1_000);

    assert_eq!(state.promises["expired"].state, "rejected_timedout");
    assert_eq!(state.promises["expired"].settlement_seq, Some(1));
}

#[test]
fn batch_timeouts_assign_sequences_by_timeout_then_id() {
    let mut state = OriginState::new("origin-a");
    for (id, timeout_at) in [
        ("b", 100),
        ("a", 100),
        ("d", 100),
        ("c", 100),
        ("h", 100),
        ("g", 100),
        ("f", 100),
        ("e", 100),
        ("early", 50),
    ] {
        create(&mut state, id, timeout_at, 0);
    }

    apply_timeouts(&mut state, 1_000);

    let expected = [
        ("early", 1),
        ("a", 2),
        ("b", 3),
        ("c", 4),
        ("d", 5),
        ("e", 6),
        ("f", 7),
        ("g", 8),
        ("h", 9),
    ];
    for (id, seq) in expected {
        assert_eq!(state.promises[id].settlement_seq, Some(seq), "{id}");
    }
}

#[test]
fn every_terminal_state_gets_a_settlement_sequence() {
    let mut state = OriginState::new("origin-a");
    let mut expected = 1;
    for terminal in [
        "resolved",
        "rejected",
        "rejected_canceled",
        "rejected_timedout",
    ] {
        let id = format!("p-{terminal}");
        create(&mut state, &id, 10_000, 1_000);
        apply_promise_settle(&mut state, &settle_data(&id, terminal), 2_000);
        assert_eq!(state.promises[&id].state, terminal);
        assert_eq!(state.promises[&id].settlement_seq, Some(expected));
        expected += 1;
    }

    create(&mut state, "timer", 100, 0);
    apply_timeouts(&mut state, 1_000);
    assert_eq!(state.promises["timer"].state, "rejected_timedout");
    assert_eq!(state.promises["timer"].settlement_seq, Some(expected));
}

#[test]
fn settlement_sequence_skips_already_settled_records() {
    let mut state = OriginState::new("origin-a");
    state.promises.insert(
        "old".to_owned(),
        StoredPromise {
            id: "old".to_owned(),
            state: "resolved".to_owned(),
            param: Value::default(),
            value: Value::default(),
            tags: std::collections::HashMap::new(),
            timeout_at: 100,
            created_at: 1,
            settled_at: Some(100),
            settlement_seq: None,
        },
    );

    settle_promise(
        &mut state,
        "old",
        "resolved",
        Value::default(),
        2_000,
        2_000,
    );
    apply_timeouts(&mut state, 3_000);

    assert_eq!(state.promises["old"].settlement_seq, None);
    assert_eq!(state.last_settlement_seq, 0);
}

#[test]
fn settlement_sequence_does_not_renumber_a_pending_record_that_has_one() {
    let mut state = OriginState::new("origin-a");
    create(&mut state, "p1", 10_000, 1_000);
    state.promises.get_mut("p1").unwrap().settlement_seq = Some(7);

    settle_promise(&mut state, "p1", "resolved", Value::default(), 2_000, 2_000);

    assert_eq!(state.promises["p1"].settlement_seq, Some(7));
    assert_eq!(state.last_settlement_seq, 0);
}

#[test]
fn settlement_sequence_is_exposed_on_both_transports() {
    let mut state = OriginState::new("origin-a");
    create(&mut state, "p1", 10_000, 1_000);
    apply_promise_settle(&mut state, &settle_data("p1", "resolved"), 2_000);

    let nats = serde_json::to_value(state.promises["p1"].to_promise()).unwrap();
    assert_eq!(json_u64(&nats["settlementSeq"]), 1);

    let http = serde_json::to_value(stored_promise_to_proto(&state.promises["p1"])).unwrap();
    assert_eq!(json_u64(&http["settlementSeq"]), 1);
}

#[test]
fn engine_capabilities_include_settlement_sequence_and_attempt() {
    assert!(ENGINE_CAPABILITIES.contains(&PROMISE_SETTLEMENT_SEQUENCE_CAPABILITY));
    assert!(ENGINE_CAPABILITIES.contains(&TASK_ATTEMPT_CAPABILITY));
}
