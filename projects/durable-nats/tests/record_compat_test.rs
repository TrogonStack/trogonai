//! Records written before settlement sequences and task attempts existed
//! must keep decoding and behaving as before.

use durable_nats::promises::{apply_promise_create, apply_promise_settle};
use durable_nats::protocol::{PromiseCreateData, PromiseSettleData, Tags, Value};
use durable_nats::state_blob::check_state_budget;
use durable_nats::store::{OriginState, PayloadLimit, StoredPromise, StoredTask};
use serde_json::json;

fn old_promise_json() -> serde_json::Value {
    json!({
        "id": "old-promise",
        "state": "resolved",
        "param": {},
        "value": {"data": "b2xk"},
        "tags": {"workflow:target": "nats://workers/main"},
        "timeoutAt": 100,
        "createdAt": 1,
        "settledAt": 100
    })
}

fn old_task_json() -> serde_json::Value {
    json!({
        "id": "old-task",
        "state": "acquired",
        "version": 3,
        "resumes": ["child"],
        "ttl": 5000,
        "pid": "worker-old",
        "timeoutAt": 9000
    })
}

#[test]
fn pre_change_promise_record_decodes_without_settlement_sequence() {
    let stored: StoredPromise = serde_json::from_value(old_promise_json()).unwrap();
    assert_eq!(stored.settlement_seq, None);
    assert_eq!(stored.settled_at, Some(100));

    let wire = serde_json::to_value(stored.to_promise()).unwrap();
    assert!(wire.get("settlementSeq").is_none());
}

#[test]
fn pre_change_task_record_decodes_without_attempt() {
    let stored: StoredTask = serde_json::from_value(old_task_json()).unwrap();
    assert_eq!(stored.attempt, None);
    assert!(!stored.attempt_ended);

    let wire = serde_json::to_value(stored.to_task()).unwrap();
    assert!(wire.get("attempt").is_none());
}

#[test]
fn pre_change_task_record_decodes_without_retry_envelope() {
    let stored: StoredTask = serde_json::from_value(old_task_json()).unwrap();
    assert_eq!(stored.attempt_count, None);
    assert_eq!(stored.policy_id, None);
    assert_eq!(stored.failure_class, None);
    assert_eq!(stored.next_retry_at, None);

    let wire = serde_json::to_value(stored.to_task()).unwrap();
    for field in ["attemptCount", "policyId", "failureClass", "nextRetryAt"] {
        assert!(wire.get(field).is_none(), "{field} must be absent: {wire}");
    }
}

/// An old record may already fill the payload limit, so a field added since must not make it larger: the engine
/// could load the origin but never save it.
#[test]
fn pre_change_origin_state_at_the_payload_limit_still_fits_when_saved() {
    let old = serde_json::to_vec(&json!({
        "origin": "o".repeat(1024),
        "promises": {},
        "tasks": {},
        "schedules": {},
        "callbacks": {},
        "listeners": {},
        "messages": [],
        "timeouts": []
    }))
    .unwrap();
    let state: OriginState = serde_json::from_slice(&old).unwrap();

    check_state_budget(&state, PayloadLimit::from_max_payload(old.len() + 256)).unwrap();
}

#[test]
fn pre_change_origin_state_decodes_and_numbers_new_settlements_from_one() {
    let mut state: OriginState = serde_json::from_value(json!({
        "origin": "old-origin",
        "promises": {
            "old-promise": old_promise_json(),
            "new-pending": {
                "id": "new-pending",
                "state": "pending",
                "param": {},
                "value": {},
                "tags": {},
                "timeoutAt": 10_000,
                "createdAt": 1
            }
        },
        "tasks": {"old-task": old_task_json()}
    }))
    .unwrap();

    assert_eq!(state.last_settlement_seq, 0);
    apply_promise_settle(
        &mut state,
        &PromiseSettleData {
            id: "new-pending".to_owned(),
            state: "resolved".to_owned(),
            value: Value::default(),
        },
        2_000,
    );

    assert_eq!(state.promises["old-promise"].settlement_seq, None);
    assert_eq!(state.promises["new-pending"].settlement_seq, Some(1));
    assert_eq!(state.tasks["old-task"].attempt, None);
}

#[test]
fn pre_change_pending_promise_still_settles_through_the_normal_path() {
    let mut state = OriginState::new("old-origin");
    apply_promise_create(
        &mut state,
        &PromiseCreateData {
            id: "p".to_owned(),
            timeout_at: Some(10_000),
            param: Value::default(),
            tags: Tags(std::collections::HashMap::new()),
        },
        1_000,
        1_000,
    );
    let mut stored = state.promises["p"].clone();
    stored.settlement_seq = None;
    state.promises.insert("p".to_owned(), stored);

    let (status, _) = apply_promise_settle(
        &mut state,
        &PromiseSettleData {
            id: "p".to_owned(),
            state: "rejected_canceled".to_owned(),
            value: Value::default(),
        },
        2_000,
    );

    assert_eq!(status, 200);
    assert_eq!(state.promises["p"].state, "rejected_canceled");
    assert_eq!(state.promises["p"].settlement_seq, Some(1));
}
