use std::collections::HashSet;

use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, VERSION};
use durable_nats::store::OriginState;
use serde_json::{json, value::RawValue, Value};

fn request(state: &mut OriginState, kind: &str, data: Value) -> Value {
    let req = RawRequest {
        kind: kind.to_owned(),
        head: RequestHead {
            corr_id: "timer-isolation".to_owned(),
            version: VERSION.to_owned(),
            origin: state.origin.clone(),
            debug_time: None,
        },
        data: RawValue::from_string(data.to_string()).unwrap(),
    };
    let response = dispatch(state, &req, None, None, 1_000, false).unwrap();
    let response: Value = serde_json::from_slice(&response).unwrap();
    assert_eq!(response["head"]["status"], 200, "{response}");
    response
}

fn subjects(state: &OriginState) -> HashSet<String> {
    state.timeouts.iter().map(|t| t.subject.clone()).collect()
}

#[test]
fn settling_a_promise_cannot_purge_another_origins_promise_timeout() {
    let mut first = OriginState::new("first.origin");
    let mut second = OriginState::new("second.origin");
    for state in [&mut first, &mut second] {
        request(
            state,
            "promise.create",
            json!({"id": "same.id", "timeoutAt": 60_000}),
        );
    }
    let first_subjects = subjects(&first);
    let second_subjects = subjects(&second);
    assert!(first_subjects.is_disjoint(&second_subjects));

    first.timeouts.clear();
    request(
        &mut first,
        "promise.settle",
        json!({"id": "same.id", "state": "resolved"}),
    );
    assert_eq!(subjects(&first), first_subjects);
    assert!(first.timeouts.iter().all(|t| t.op == "purge"));
}

#[test]
fn task_timeout_registration_and_release_stay_inside_their_origin() {
    let mut first = OriginState::new("first.origin");
    let mut second = OriginState::new("second.origin");
    for state in [&mut first, &mut second] {
        request(
            state,
            "task.create",
            json!({
                "pid": "worker", "ttl": 5_000,
                "action": {"kind": "promise.create", "data": {
                    "id": "same.id", "timeoutAt": 60_000,
                    "tags": {"workflow:target": "nats://worker"}
                }}
            }),
        );
    }
    let first_subjects = subjects(&first);
    let second_subjects = subjects(&second);
    assert_eq!(first_subjects.len(), 2);
    assert!(first_subjects.is_disjoint(&second_subjects));

    first.timeouts.clear();
    request(
        &mut first,
        "task.release",
        json!({"id": "same.id", "version": 1}),
    );
    assert_eq!(first.timeouts.len(), 1);
    assert!(subjects(&first).is_subset(&first_subjects));
    assert!(subjects(&first).is_disjoint(&second_subjects));
}

#[test]
fn scheduled_tasks_with_the_same_slash_id_carry_their_own_origin() {
    for origin in ["first.origin", "second.origin"] {
        let mut state = OriginState::new(origin);
        request(
            &mut state,
            "schedule.create",
            json!({
                "id": "job", "cron": "* * * * *", "promiseId": "job/{{.timestamp}}",
                "promiseTimeout": 60_000, "promiseTags": {"workflow:target": "nats://worker"}
            }),
        );

        let timer = state.timeouts.pop().unwrap().message.unwrap();
        let timeout: RawRequest = serde_json::from_str(timer.get()).unwrap();
        assert_eq!(timeout.head.origin, origin);
        assert!(dispatch(&mut state, &timeout, None, None, 60_000, false).is_none());

        let occurrence = state.messages.pop().unwrap();
        let create: RawRequest = serde_json::from_str(occurrence.message.get()).unwrap();
        assert_eq!(create.kind, "promise.create");
        assert_eq!(create.head.origin, origin);
        let reply = dispatch(&mut state, &create, None, None, 60_000, false).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&reply).unwrap()["head"]["status"],
            200
        );

        let delivery = state.messages.pop().unwrap();
        assert_eq!(delivery.address, "nats://worker");
        let execute: Value = serde_json::from_str(delivery.message.get()).unwrap();
        assert_eq!(execute["kind"], "execute");
        assert_eq!(execute["data"]["task"]["id"], "job/60000");
        assert_eq!(execute["data"]["task"]["origin"], origin);
    }
}

#[test]
fn deleting_a_schedule_cannot_purge_another_origins_cron() {
    let mut first = OriginState::new("first.origin");
    let mut second = OriginState::new("second.origin");
    for state in [&mut first, &mut second] {
        request(
            state,
            "schedule.create",
            json!({
                "id": "same.id", "cron": "* * * * *", "promiseId": "run-{{.timestamp}}", "promiseTimeout": 60_000
            }),
        );
    }
    let first_subjects = subjects(&first);
    let second_subjects = subjects(&second);
    assert!(first_subjects.is_disjoint(&second_subjects));

    first.timeouts.clear();
    request(&mut first, "schedule.delete", json!({"id": "same.id"}));
    assert_eq!(subjects(&first), first_subjects);
    assert!(first.timeouts.iter().all(|t| t.op == "purge"));
}
