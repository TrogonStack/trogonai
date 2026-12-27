use durable_nats::engine::EngineInfo;
use durable_nats::handler::dispatch;
use durable_nats::protocol::{RawRequest, RequestHead, MAX_OBJECT_VERSION, VERSION};
use durable_nats::store::OriginState;
use serde_json::{json, value::to_raw_value, Value};

fn call(state: &mut OriginState, kind: &str, data: Value, status: u16) -> Value {
    at(state, kind, data, status, 1_700_000_000_000)
}

fn at(state: &mut OriginState, kind: &str, data: Value, status: u16, now: i64) -> Value {
    let req = RawRequest {
        kind: kind.into(),
        head: RequestHead {
            corr_id: "object-test".into(),
            origin: state.origin.clone(),
            version: VERSION.into(),
            debug_time: None,
        },
        data: to_raw_value(&data).unwrap(),
    };
    let bytes = dispatch(state, &req, None, None, now, false).unwrap();
    let mut reply: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(reply["kind"], kind);
    assert_eq!(reply["head"]["status"], status, "{data} -> {reply}");
    reply["data"].take()
}

fn address() -> Value {
    json!({"name":"accounts", "key":"alice"})
}

fn write(expected_version: u64, data: &str) -> Value {
    let mut request = address();
    request["expectedVersion"] = json!(expected_version);
    request["state"] = json!({"data":data});
    request
}

fn command() -> Value {
    let mut request = write(0, "YQ");
    request["commandId"] = json!("deposit-42");
    request["fingerprint"] = json!("af01".repeat(16));
    request["result"] = json!({"data":"Yg", "headers":{"type":"balance"}});
    request
}

#[test]
fn objects_are_independent_of_workflows_and_absent_in_legacy_state() {
    assert!(EngineInfo::current()
        .capabilities
        .iter()
        .any(|c| c == "object.state.v1"));
    let legacy = serde_json::to_value(OriginState::new("a")).unwrap();
    assert!(legacy.get("objects").is_none());
    let mut state: OriginState = serde_json::from_value(legacy.clone()).unwrap();
    assert_eq!(
        call(&mut state, "object.get", address(), 200),
        json!({"version":0})
    );
    assert_eq!(serde_json::to_value(&state).unwrap(), legacy);

    assert_eq!(
        call(&mut state, "object.commit", write(0, "YQ"), 200),
        json!({"version":1, "committed":true, "duplicate":false})
    );
    assert_eq!(
        call(&mut state, "object.get", address(), 200),
        json!({"version":1,"state":{"data":"YQ"}})
    );
    let mut snapshot = serde_json::to_value(&state).unwrap();
    snapshot.as_object_mut().unwrap().remove("objects");
    assert_eq!(snapshot, legacy);
}

#[test]
fn origin_name_and_key_scope_state_and_receipts_without_separator_collisions() {
    let mut state = OriginState::new("a");
    let mut other = OriginState::new("b");
    for (name, key) in [("a/b", "c"), ("a", "b/c"), ("a", "c"), ("a/b", "b/c")] {
        let mut request = command();
        request["name"] = json!(name);
        request["key"] = json!(key);
        request["state"]["data"] = json!(format!("{name}:{key}"));
        assert_eq!(
            call(&mut state, "object.commit", request, 200)["duplicate"],
            false
        );
    }
    for (name, key) in [("a/b", "c"), ("a", "b/c"), ("a", "c"), ("a/b", "b/c")] {
        let read = json!({"name":name,"key":key,"commandId":"deposit-42"});
        let result = call(&mut state, "object.get", read.clone(), 200);
        assert_eq!(result["state"]["data"], format!("{name}:{key}"));
        assert_eq!(result["receipt"]["version"], 1);
        assert_eq!(
            call(&mut other, "object.get", read, 200),
            json!({"version":0})
        );
    }
}

#[test]
fn stale_writes_never_create_objects_or_consume_command_ids() {
    let mut state = OriginState::new("a");
    let before = serde_json::to_value(&state).unwrap();
    assert_eq!(
        call(&mut state, "object.commit", write(1, "YQ"), 200),
        json!({"version":0, "committed":false, "duplicate":false})
    );
    assert_eq!(serde_json::to_value(&state).unwrap(), before);

    call(&mut state, "object.commit", write(0, "Yg"), 200);
    let before = serde_json::to_value(&state).unwrap();
    assert_eq!(
        call(&mut state, "object.commit", command(), 200),
        json!({"version":1, "committed":false, "duplicate":false})
    );
    assert_eq!(serde_json::to_value(&state).unwrap(), before);

    let mut rebased = command();
    rebased["expectedVersion"] = json!(1);
    let result = call(&mut state, "object.commit", rebased, 200);
    assert_eq!(result["receipt"]["version"], 2);
    assert_eq!(result["committed"], true);
    assert_eq!(result["duplicate"], false);
}

#[test]
fn retry_after_reload_and_another_write_recovers_the_original_result() {
    let mut state = OriginState::new("a");
    let request = command();
    let receipt =
        json!({"version":1, "fingerprint":request["fingerprint"],"result":request["result"]});
    assert_eq!(
        call(&mut state, "object.commit", request.clone(), 200),
        json!({"version":1,"committed":true,"duplicate":false,"receipt":receipt})
    );
    call(&mut state, "object.commit", write(1, "Yw"), 200);
    let encoded = serde_json::to_vec(&state).unwrap();
    let mut restored: OriginState = serde_json::from_slice(&encoded).unwrap();
    let mut read = address();
    read["commandId"] = request["commandId"].clone();
    assert_eq!(
        call(&mut restored, "object.get", read, 200),
        json!({"version":2,"state":{"data":"Yw"},"receipt":receipt})
    );
    assert_eq!(
        call(&mut restored, "object.commit", request.clone(), 200),
        json!({"version":1,"committed":true,"duplicate":true,"receipt":receipt})
    );
    let mut conflicting = request;
    conflicting["fingerprint"] = json!("1".repeat(64));
    assert_eq!(
        call(&mut restored, "object.commit", conflicting, 409)["code"],
        "command_conflict"
    );
    assert_eq!(
        call(&mut restored, "object.get", address(), 200),
        json!({"version":2,"state":{"data":"Yw"}})
    );
    assert_eq!(
        serde_json::to_value(&restored).unwrap(),
        serde_json::to_value(&state).unwrap()
    );
}

#[test]
fn object_receipts_keep_only_the_latest_bounded_history() {
    let mut state = OriginState::new("receipts");
    for version in 0..130_u64 {
        let mut request = write(version, "YQ");
        request["commandId"] = json!(format!("command-{version}"));
        request["fingerprint"] = json!(format!("{version:064x}"));
        assert_eq!(
            call(&mut state, "object.commit", request, 200)["committed"],
            true
        );
    }

    let object = &state.objects["accounts"]["alice"];
    assert_eq!(object.receipts.len(), 128);

    let mut evicted = address();
    evicted["commandId"] = json!("command-1");
    assert_eq!(
        call(&mut state, "object.get", evicted, 200)["receipt"],
        Value::Null
    );

    let mut retained = address();
    retained["commandId"] = json!("command-2");
    assert_eq!(
        call(&mut state, "object.get", retained, 200)["receipt"]["version"],
        3
    );
}

#[test]
fn malformed_identity_version_and_command_inputs_cannot_mutate_state() {
    let mut state = OriginState::new("a");
    for key in ["name", "key", "commandId"] {
        for invalid in ["", "a\0b"] {
            let mut read = address();
            read[key] = json!(invalid);
            call(&mut state, "object.get", read, 400);
            let mut commit = command();
            commit[key] = json!(invalid);
            call(&mut state, "object.commit", commit, 400);
        }
    }
    for field in ["state", "expectedVersion", "commandId", "fingerprint"] {
        let mut commit = command();
        commit.as_object_mut().unwrap().remove(field);
        call(&mut state, "object.commit", commit, 400);
    }
    for hash in ["1".repeat(63), "A".repeat(64), "g".repeat(64)] {
        let mut commit = command();
        commit["fingerprint"] = json!(hash);
        call(&mut state, "object.commit", commit, 400);
    }
    let mut orphaned_result = write(0, "YQ");
    orphaned_result["result"] = json!({});
    call(&mut state, "object.commit", orphaned_result, 400);
    call(
        &mut state,
        "object.commit",
        write(MAX_OBJECT_VERSION + 1, "YQ"),
        400,
    );
    assert!(state.objects.is_empty());
}

#[test]
fn final_safe_version_can_be_retried_but_never_incremented() {
    let mut state = OriginState::new("a");
    call(&mut state, "object.commit", write(0, "YQ"), 200);
    state
        .objects
        .get_mut("accounts")
        .unwrap()
        .get_mut("alice")
        .unwrap()
        .version = MAX_OBJECT_VERSION - 1;
    let mut final_write = command();
    final_write["expectedVersion"] = json!(MAX_OBJECT_VERSION - 1);
    final_write.as_object_mut().unwrap().remove("result");
    let committed = call(&mut state, "object.commit", final_write.clone(), 200);
    assert_eq!(committed["version"], MAX_OBJECT_VERSION);
    assert!(committed["receipt"].get("result").is_none());
    let before = serde_json::to_value(&state).unwrap();
    assert_eq!(
        call(
            &mut state,
            "object.commit",
            write(MAX_OBJECT_VERSION, "Yg"),
            409
        )["code"],
        "version_exhausted"
    );
    assert_eq!(
        call(&mut state, "object.commit", final_write, 200)["duplicate"],
        true
    );
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
}

fn acquire() -> Value {
    json!({"name":"accounts","key":"alice","action":"acquire","leaseMs":1000})
}

fn release(token: &Value) -> Value {
    json!({"name":"accounts","key":"alice","action":"release","turnToken":token})
}

#[test]
fn exclusive_turns_fence_crashed_owners_even_when_the_object_version_never_changed() {
    assert!(EngineInfo::current()
        .capabilities
        .iter()
        .any(|c| c == "object.turn.v1"));
    let mut state = OriginState::new("group");
    let token = at(&mut state, "object.turn", acquire(), 200, 10)["turnToken"].clone();
    assert!(token.is_string());
    assert_eq!(
        at(&mut state, "object.get", address(), 200, 11),
        json!({"version":0})
    );
    assert_eq!(
        at(&mut state, "object.commit", command(), 409, 11)["code"],
        "turn_busy"
    );
    let mut renew = acquire();
    renew["action"] = json!("renew");
    renew["turnToken"] = token.clone();
    assert_eq!(
        at(&mut state, "object.turn", renew.clone(), 200, 800),
        json!({"granted":true,"turnToken":token})
    );
    let mut state: OriginState =
        serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
    let denied = json!({"granted":false});
    assert_eq!(at(&mut state, "object.turn", acquire(), 200, 1799), denied);
    assert_eq!(
        at(&mut state, "object.turn", renew.clone(), 200, 1800),
        denied
    );
    let mut stale = command();
    stale["turnToken"] = token.clone();
    assert_eq!(
        at(&mut state, "object.turn.commit", stale.clone(), 409, 1800)["code"],
        "turn_lost"
    );
    let next = at(&mut state, "object.turn", acquire(), 200, 1800)["turnToken"].clone();
    assert_ne!(token, next);
    assert_eq!(
        at(&mut state, "object.turn", release(&token), 200, 1801),
        denied
    );
    assert_eq!(at(&mut state, "object.turn", renew, 200, 1801), denied);
    assert_eq!(
        at(&mut state, "object.turn.commit", stale, 409, 1801)["code"],
        "turn_lost"
    );
    assert_eq!(at(&mut state, "object.turn", acquire(), 200, 1801), denied);
    let mut commit = command();
    commit["turnToken"] = next;
    assert_eq!(
        at(&mut state, "object.turn.commit", commit.clone(), 200, 1802)["version"],
        1
    );
    assert!(state.object_turns.leases.is_empty());
    let third = at(&mut state, "object.turn", acquire(), 200, 1802)["turnToken"].clone();
    assert_eq!(
        at(&mut state, "object.turn.commit", commit.clone(), 200, 1803)["duplicate"],
        true
    );
    commit["fingerprint"] = json!("f".repeat(64));
    assert_eq!(
        at(&mut state, "object.turn.commit", commit, 409, 1803)["code"],
        "command_conflict"
    );
    assert_eq!(at(&mut state, "object.turn", acquire(), 200, 1804), denied);
    assert_eq!(
        at(&mut state, "object.turn", release(&third), 200, 1805),
        json!({"granted":true})
    );
    assert_eq!(
        at(&mut state, "object.commit", write(1, "Yg"), 200, 1806)["committed"],
        true
    );
}

#[test]
fn turn_validation_and_isolation() {
    let mut state = OriginState::new("scope");
    assert!(serde_json::to_value(&state)
        .unwrap()
        .get("objectTurns")
        .is_none());
    for (field, value) in [
        ("name", json!("")),
        ("key", json!("\0")),
        ("action", json!("other")),
        ("action", json!("renew")),
        ("action", json!("release")),
        ("leaseMs", json!(999)),
        ("leaseMs", json!(300001)),
        ("leaseMs", Value::Null),
        ("turnToken", json!("foreign")),
    ] {
        let mut request = acquire();
        request[field] = value;
        call(&mut state, "object.turn", request, 400);
    }
    call(&mut state, "object.turn.commit", command(), 400);
    let mut invalid = command();
    invalid["turnToken"] = json!("unexpected");
    call(&mut state, "object.commit", invalid, 400);
    assert_eq!(state.object_turns.last_token, 0);
    let token = call(&mut state, "object.turn", acquire(), 200)["turnToken"].clone();
    for (field, other) in [("name", "other"), ("key", "bob")] {
        let mut request = acquire();
        request[field] = json!(other);
        assert_eq!(
            call(&mut state, "object.turn", request, 200)["granted"],
            true
        );
        let mut foreign = command();
        foreign[field] = json!(other);
        foreign["turnToken"] = token.clone();
        assert_eq!(
            call(&mut state, "object.turn.commit", foreign, 409)["code"],
            "turn_lost"
        );
    }
    assert_eq!(
        call(
            &mut OriginState::new("other"),
            "object.turn",
            acquire(),
            200
        )["granted"],
        true
    );
    let mut write = write(1, "YQ");
    write["turnToken"] = token.clone();
    assert_eq!(
        call(&mut state, "object.turn.commit", write, 200)["committed"],
        false
    );
    assert_eq!(
        call(&mut state, "object.turn", acquire(), 200)["granted"],
        false
    );
    assert_eq!(
        call(&mut state, "object.turn", release(&token), 200)["granted"],
        true
    );
    assert_eq!(
        call(&mut state, "object.turn", release(&token), 200)["granted"],
        false
    );
    assert!(state.objects.is_empty());
}

fn waiter(action: &str, id: &str) -> Value {
    let mut request = address();
    request["action"] = json!(action);
    request["waiterId"] = json!(id);
    if action != "withdraw" {
        request["leaseMs"] = json!(1000);
    }
    request
}

#[test]
fn registration_order_survives_reload_reversed_polling_and_legacy_contenders() {
    assert!(EngineInfo::current()
        .capabilities
        .iter()
        .any(|c| c == "object.turn.fifo.v1"));
    let mut state = OriginState::new("group");
    let owner = call(&mut state, "object.turn", acquire(), 200);
    let legacy = serde_json::to_value(&state).unwrap();
    assert!(legacy["objectTurns"].get("queues").is_none());
    let mut state: OriginState = serde_json::from_value(legacy).unwrap();
    for (id, position) in [("a", 1), ("b", 2), ("a", 1), ("c", 3)] {
        assert_eq!(
            call(&mut state, "object.turn", waiter("enqueue", id), 200),
            json!({"granted":false, "position":position})
        );
    }
    let mut state: OriginState =
        serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    call(&mut state, "object.turn", release(&owner["turnToken"]), 200);
    assert_eq!(
        call(&mut state, "object.turn", waiter("poll", "b"), 200)["position"],
        2
    );
    assert_eq!(
        call(&mut state, "object.turn", acquire(), 200),
        json!({"granted":false})
    );
    assert_eq!(
        call(&mut state, "object.commit", write(0, "YQ"), 409)["code"],
        "turn_busy"
    );
    assert_eq!(
        call(&mut state, "object.turn", waiter("enqueue", "d"), 200)["position"],
        4
    );
    let first = call(&mut state, "object.turn", waiter("poll", "a"), 200);
    assert_eq!(first, json!({"granted":true,"turnToken":"2"}));
    let mut renew = acquire();
    renew["action"] = json!("renew");
    renew["turnToken"] = first["turnToken"].clone();
    assert_eq!(call(&mut state, "object.turn", renew, 200), first);
    for action in ["poll", "enqueue"] {
        assert_eq!(
            call(&mut state, "object.turn", waiter(action, "a"), 200),
            first
        );
    }
    assert_eq!(
        call(&mut state, "object.turn", waiter("withdraw", "a"), 200)["granted"],
        false
    );
    let mut write = command();
    write["turnToken"] = first["turnToken"].clone();
    assert_eq!(
        call(&mut state, "object.turn.commit", write, 200)["version"],
        1
    );
    assert_eq!(
        call(&mut state, "object.commit", command(), 200)["duplicate"],
        true
    );
    assert_eq!(
        call(&mut state, "object.turn", waiter("poll", "a"), 200),
        json!({"granted":false})
    );
    assert_eq!(
        call(&mut state, "object.turn", waiter("poll", "c"), 200)["position"],
        2
    );
    for id in ["d", "b"] {
        for removed in [true, false] {
            assert_eq!(
                call(&mut state, "object.turn", waiter("withdraw", id), 200)["granted"],
                removed
            );
        }
    }
    assert_eq!(
        call(&mut state, "object.turn", waiter("poll", "c"), 200)["turnToken"],
        "3"
    );
    assert!(state.object_turns.queues.is_empty());
}

#[test]
fn abandoned_waiters_expire_without_reordering_or_requeueing_survivors() {
    let mut state = OriginState::new("one");
    at(
        &mut state,
        "object.turn",
        waiter("enqueue", "owner"),
        200,
        0,
    );
    for id in ["gone", "live", "tail"] {
        at(&mut state, "object.turn", waiter("enqueue", id), 200, 10);
    }
    for field in ["name", "key"] {
        let mut other = waiter("enqueue", "live");
        other[field] = json!("other");
        assert_eq!(
            at(&mut state, "object.turn", other, 200, 100)["granted"],
            true
        );
    }
    assert_eq!(
        at(
            &mut OriginState::new("two"),
            "object.turn",
            waiter("enqueue", "live"),
            200,
            100
        )["granted"],
        true
    );
    let before = serde_json::to_value(&state).unwrap();
    assert_eq!(
        at(&mut state, "object.turn", waiter("poll", "live"), 200, 200)["position"],
        2
    );
    assert_eq!(serde_json::to_value(&state).unwrap(), before);
    for id in ["live", "tail"] {
        assert_eq!(
            at(&mut state, "object.turn", waiter("poll", id), 200, 2510)["granted"],
            false
        );
    }
    assert_eq!(
        at(&mut state, "object.turn", waiter("poll", "live"), 200, 5009)["position"],
        2
    );
    assert_eq!(
        at(&mut state, "object.turn", waiter("poll", "gone"), 200, 5010),
        json!({"granted":false})
    );
    assert_eq!(
        at(&mut state, "object.turn", waiter("poll", "tail"), 200, 5010)["position"],
        2
    );
    assert_eq!(
        at(&mut state, "object.turn", waiter("poll", "live"), 200, 5010)["granted"],
        true
    );
    assert_eq!(
        at(&mut state, "object.commit", write(0, "YQ"), 409, 10009)["code"],
        "turn_busy"
    );
    assert_eq!(
        at(&mut state, "object.commit", write(0, "YQ"), 200, 10010)["committed"],
        true
    );
    assert_eq!(
        at(
            &mut state,
            "object.turn",
            waiter("poll", "tail"),
            200,
            10010
        ),
        json!({"granted":false})
    );
    assert!(state.object_turns.queues.is_empty());
    assert!(state.object_turns.leases.is_empty());
}

#[test]
fn replayed_completed_waiters_after_release_get_a_fresh_grant() {
    let mut state = OriginState::new("replay");
    let first = call(
        &mut state,
        "object.turn",
        waiter("enqueue", "client-1"),
        200,
    );
    assert_eq!(first["granted"], true);
    let token = first["turnToken"].clone();
    assert_eq!(
        call(&mut state, "object.turn", release(&token), 200),
        json!({"granted":true})
    );

    let replay = call(
        &mut state,
        "object.turn",
        waiter("enqueue", "client-1"),
        200,
    );
    assert_eq!(replay["granted"], true);
    assert_ne!(replay["turnToken"], token);
    assert_eq!(
        state.object_turns.leases["accounts"]["alice"].token,
        replay["turnToken"]
    );

    assert_eq!(
        call(
            &mut state,
            "object.turn",
            release(&replay["turnToken"]),
            200
        ),
        json!({"granted":true})
    );
    let fresh = call(&mut state, "object.turn", acquire(), 200);
    assert_eq!(fresh["granted"], true);
    assert_ne!(fresh["turnToken"], replay["turnToken"]);
    assert_ne!(fresh["turnToken"], token);
}

#[test]
fn malformed_queue_requests_never_register_waiters() {
    let mut state = OriginState::new("test");
    for id in ["".to_owned(), "a\0b".to_owned(), "🦀".repeat(129)] {
        call(&mut state, "object.turn", waiter("enqueue", &id), 400);
    }
    for (action, field, value) in [
        ("acquire", "waiterId", json!("a")),
        ("enqueue", "leaseMs", Value::Null),
        ("poll", "waiterId", Value::Null),
        ("poll", "turnToken", json!("x")),
        ("withdraw", "leaseMs", json!(1000)),
        ("withdraw", "turnToken", json!("x")),
    ] {
        let mut invalid = waiter(action, "a");
        invalid[field] = value;
        call(&mut state, "object.turn", invalid, 400);
    }
    assert_eq!(state.object_turns.last_token, 0);
    assert!(state.object_turns.queues.is_empty());
    assert_eq!(
        call(
            &mut state,
            "object.turn",
            waiter("enqueue", &"🦀".repeat(128)),
            200
        )["granted"],
        true
    );
}

mod invocations {
    use super::*;

    mod coordination;
    mod protection;

    fn submit(id: &str) -> Value {
        json!({"name":"accounts","key":"alice","invocationId":id,"method":"add","action":"submit","input":{"data":"Mw"}})
    }

    fn inspect(id: &str, action: &str) -> Value {
        json!({"name":"accounts","key":"alice","invocationId":id,"action":action})
    }

    fn claim(method: &str) -> Value {
        json!({"name":"accounts","method":method,"leaseMs":1000,"action":"claim"})
    }

    fn owner(record: &Value, action: &str) -> Value {
        let mut data = inspect(record["invocationId"].as_str().unwrap(), action);
        data["key"] = record["key"].clone();
        data["turnToken"] = record["turnToken"].clone();
        match action {
            "checkpoint" | "complete" => {
                data["checkpointIndex"] = record["checkpointIndex"].clone();
                data["state"] = json!({"data":"Mw"});
                data[if action == "checkpoint" {
                    "progress"
                } else {
                    "result"
                }] = json!({"data":"Mw"});
            }
            "renew" => data["leaseMs"] = json!(1000),
            "fail" => data["retryable"] = json!(true),
            "suspend" | "waitchild" | "readsteering" => (),
            _ => unreachable!(),
        }
        data
    }

    fn invoke(state: &mut OriginState, data: Value, now: i64) -> Value {
        at(state, "object.invoke", data, 200, now)
    }

    #[test]
    fn offline_submission_is_idempotent_and_only_a_compatible_worker_can_claim() {
        assert!(EngineInfo::current()
            .capabilities
            .iter()
            .any(|c| c == "object.invoke.v1"));
        let mut state = OriginState::new("one");
        assert!(serde_json::to_value(&state)
            .unwrap()
            .get("actorInboxes")
            .is_none());
        let accepted = invoke(&mut state, submit("a"), 0);
        assert_eq!(
            accepted,
            json!({"status":"queued","name":"accounts","key":"alice","invocationId":"a",
            "sequence":1,"attempt":0,"method":"add","input":{"data":"Mw"},"maxAttempts":3,"checkpointIndex":0})
        );
        let mut state: OriginState =
            serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(invoke(&mut state, submit("a"), 10000), accepted);
        for (field, value) in [
            ("method", json!("other")),
            ("input", json!({"data":"NA"})),
            ("maxAttempts", json!(2)),
        ] {
            let mut other = submit("a");
            other[field] = value;
            assert_eq!(
                at(&mut state, "object.invoke", other, 409, 10000)["code"],
                "invocation_conflict"
            );
        }
        let mut b = submit("b");
        b["method"] = json!("other");
        assert_eq!(invoke(&mut state, b, 10000)["sequence"], 2);
        assert_eq!(
            invoke(&mut state, claim("other"), 10000),
            json!({"status":"idle"})
        );
        let grant = invoke(&mut state, claim("add"), 10000);
        assert_eq!(grant["invocationId"], "a");
        assert!(grant.get("state").is_none());
        assert!(invoke(&mut state, inspect("a", "get"), 10001)
            .get("turnToken")
            .is_none());
        let mut bob = submit("a");
        bob["key"] = json!("bob");
        assert_eq!(invoke(&mut state, bob, 10001)["sequence"], 1);
        assert_eq!(invoke(&mut state, claim("add"), 10001)["key"], "bob");
        assert_eq!(
            invoke(&mut state, claim("add"), 10001),
            json!({"status":"idle"})
        );
        assert_eq!(
            invoke(&mut OriginState::new("two"), claim("add"), 10001),
            json!({"status":"idle"})
        );
    }

    #[test]
    fn checkpoints_survive_replacement_and_old_owners_cannot_write() {
        let mut s = OriginState::new("one");
        for id in ["a", "b"] {
            invoke(&mut s, submit(id), 0);
        }
        let mut first = invoke(&mut s, claim("add"), 1);
        let cp = owner(&first, "checkpoint");
        let stored = invoke(&mut s, cp.clone(), 2);
        assert_eq!(stored["checkpointIndex"], 1);
        assert_eq!(stored["status"], "running");
        assert!(stored.get("result").is_none());
        assert_eq!(
            at(&mut s, "object.get", address(), 200, 2),
            json!({"state":{"data":"Mw"},"version":1})
        );
        assert_eq!(at(&mut s, "object.invoke", cp, 409, 3)["code"], "turn_lost");
        assert_eq!(
            at(&mut s, "object.invoke", owner(&first, "complete"), 409, 3)["code"],
            "turn_lost"
        );
        first["checkpointIndex"] = json!(1);
        invoke(&mut s, owner(&first, "renew"), 500);
        let mut s: OriginState = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(invoke(&mut s, claim("add"), 1499)["status"], "idle");
        assert_eq!(
            invoke(&mut s, inspect("a", "get"), 1500)["status"],
            "queued"
        );
        assert_eq!(
            at(
                &mut s,
                "object.invoke",
                owner(&first, "complete"),
                409,
                1500
            )["code"],
            "turn_lost"
        );
        let second = invoke(&mut s, claim("add"), 1500);
        assert_eq!(second["invocationId"], "a");
        assert_eq!(second["sequence"], 1);
        assert_eq!(second["attempt"], 2);
        assert_eq!(second["state"], json!({"data":"Mw"}));
        assert_eq!(second["progress"], second["state"]);
        assert_ne!(first["turnToken"], second["turnToken"]);
        for action in ["renew", "fail", "checkpoint", "complete"] {
            assert_eq!(
                at(&mut s, "object.invoke", owner(&first, action), 409, 1501)["code"],
                "turn_lost"
            );
        }
        let done = invoke(&mut s, owner(&second, "complete"), 1501);
        assert_eq!(done["status"], "succeeded");
        assert_eq!(done["result"], second["state"]);
        assert_eq!(invoke(&mut s, claim("add"), 1502)["invocationId"], "b");
        assert_eq!(invoke(&mut s, submit("a"), 1503), done);
        assert_eq!(invoke(&mut s, inspect("a", "cancel"), 1503), done);
        assert_eq!(at(&mut s, "object.get", address(), 200, 1504)["version"], 2);
    }

    #[test]
    fn terminal_failure_expiry_and_cancellation_unblock_the_next_call() {
        let mut s = OriginState::new("one");
        for id in ["a", "b", "c", "d", "e"] {
            let mut request = submit(id);
            request["maxAttempts"] = json!(2);
            invoke(&mut s, request, 0);
        }
        assert_eq!(
            invoke(&mut s, inspect("d", "cancel"), 0)["status"],
            "cancelled"
        );
        let a = invoke(&mut s, claim("add"), 1);
        assert_eq!(invoke(&mut s, owner(&a, "fail"), 2)["status"], "queued");
        assert_eq!(invoke(&mut s, claim("add"), 2)["attempt"], 2);
        let b = invoke(&mut s, claim("add"), 1002);
        assert_eq!(b["invocationId"], "b");
        assert_eq!(
            invoke(&mut s, inspect("a", "get"), 1003)["status"],
            "failed"
        );
        let mut fail = owner(&b, "fail");
        fail["retryable"] = json!(false);
        assert_eq!(invoke(&mut s, fail, 1003)["status"], "failed");
        let c = invoke(&mut s, claim("add"), 1004);
        assert_eq!(
            invoke(&mut s, inspect("c", "cancel"), 1004)["status"],
            "cancelled"
        );
        at(&mut s, "object.invoke", owner(&c, "complete"), 409, 1005);
        assert_eq!(invoke(&mut s, claim("add"), 1005)["invocationId"], "e");
    }

    #[test]
    fn live_and_durable_turns_respect_each_others_registration_order() {
        let mut s = OriginState::new("one");
        let held = at(&mut s, "object.turn", acquire(), 200, 0);
        at(&mut s, "object.turn", waiter("enqueue", "live1"), 200, 1);
        invoke(&mut s, submit("a"), 2);
        at(&mut s, "object.turn", waiter("enqueue", "live2"), 200, 3);
        invoke(&mut s, submit("b"), 4);
        at(&mut s, "object.turn", release(&held["turnToken"]), 200, 5);
        assert_eq!(invoke(&mut s, claim("add"), 6)["status"], "idle");
        let first = at(&mut s, "object.turn", waiter("poll", "live1"), 200, 7);
        let mut commit = command();
        commit["turnToken"] = first["turnToken"].clone();
        at(&mut s, "object.turn.commit", commit, 200, 8);
        assert_eq!(
            at(&mut s, "object.turn", waiter("poll", "live2"), 200, 9)["position"],
            1
        );
        assert_eq!(
            at(&mut s, "object.commit", write(1, "YQ"), 409, 9)["code"],
            "turn_busy"
        );
        let a = invoke(&mut s, claim("add"), 10);
        assert_eq!(a["state"], json!({"data":"YQ"}));
        invoke(&mut s, owner(&a, "complete"), 11);
        assert_eq!(invoke(&mut s, claim("add"), 12)["status"], "idle");
        assert_eq!(
            at(&mut s, "object.turn", waiter("poll", "live2"), 200, 13)["granted"],
            true
        );
        assert_eq!(invoke(&mut s, claim("add"), 1013)["invocationId"], "b");
        assert_eq!(
            at(&mut s, "object.turn", acquire(), 200, 1014)["granted"],
            false
        );
        invoke(&mut s, inspect("b", "cancel"), 1015);
        assert_eq!(
            at(&mut s, "object.turn", acquire(), 200, 1015)["granted"],
            true
        );
    }

    #[test]
    fn malformed_submissions_and_claims_create_no_inbox() {
        let mut s = OriginState::new("one");
        for (field, value) in [
            ("method", json!("")),
            ("name", json!("\0")),
            ("key", Value::Null),
            ("invocationId", json!("")),
            ("input", json!({})),
            ("maxAttempts", json!(0)),
            ("maxAttempts", json!(101)),
            ("leaseMs", json!(1000)),
        ] {
            let mut req = submit("a");
            req[field] = value;
            at(&mut s, "object.invoke", req, 400, 0);
        }
        for action in ["get", "cancel"] {
            let mut invalid = inspect("a", action);
            invalid["turnToken"] = json!("unexpected");
            at(&mut s, "object.invoke", invalid, 400, 0);
        }
        let mut bad = claim("add");
        bad["leaseMs"] = json!(999);
        at(&mut s, "object.invoke", bad, 400, 0);
        at(&mut s, "object.invoke", inspect("missing", "get"), 404, 0);
        assert!(s.actor_inboxes.is_empty());
    }

    #[test]
    fn suspension_survives_an_offline_wait_and_restarts_at_the_logical_head() {
        let mut s = OriginState::new("one");
        let mut request = submit("a");
        request["maxAttempts"] = json!(1);
        invoke(&mut s, request, 0);
        invoke(&mut s, submit("b"), 0);
        let grant = invoke(&mut s, claim("add"), 1);
        let mut suspend = owner(&grant, "suspend");
        suspend["waitId"] = json!("approval");
        assert_eq!(invoke(&mut s, suspend, 2)["status"], "suspended");

        // A snapshot written by the old engine carries a five-minute deadline.
        let mut snapshot = serde_json::to_value(&s).unwrap();
        snapshot["actorInboxes"]["accounts"]["alice"]["records"]["a"]["wait_timeout_at"] =
            json!(300_002);
        let mut s: OriginState = serde_json::from_value(snapshot).unwrap();
        let week = 7 * 24 * 60 * 60 * 1_000;
        let parked = invoke(&mut s, inspect("a", "get"), week);
        assert_eq!(parked["status"], "suspended");
        assert_eq!(parked["waitId"], "approval");
        assert_eq!(invoke(&mut s, claim("add"), week)["status"], "idle");
        at(&mut s, "object.invoke", owner(&grant, "renew"), 409, week);
        let mut resume = inspect("a", "resume");
        resume["waitId"] = json!("approval");
        resume["value"] = json!({"data":"b2s"});
        assert_eq!(invoke(&mut s, resume.clone(), week)["status"], "queued");
        at(&mut s, "object.invoke", resume, 409, week);

        let mut s: OriginState = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        let resumed = invoke(&mut s, claim("add"), week * 2);
        assert_eq!(resumed["invocationId"], "a");
        assert_eq!(resumed["attempt"], 1);
        assert_eq!(resumed["resumeValue"], json!({"data":"b2s"}));
        assert_eq!(invoke(&mut s, claim("add"), week * 2)["status"], "idle");
        invoke(&mut s, owner(&resumed, "complete"), week * 2);
        assert_eq!(invoke(&mut s, claim("add"), week * 2)["invocationId"], "b");
    }

    #[test]
    fn resume_requires_the_recorded_wait_id() {
        let mut s = OriginState::new("one");
        invoke(&mut s, submit("a"), 0);
        let mut suspend = inspect("a", "suspend");
        suspend["waitId"] = json!("approval");
        assert_eq!(invoke(&mut s, suspend, 1)["status"], "suspended");

        assert_eq!(
            at(&mut s, "object.invoke", inspect("a", "resume"), 409, 2)["code"],
            "not_suspended"
        );
        let mut wrong = inspect("a", "resume");
        wrong["waitId"] = json!("different");
        assert_eq!(
            at(&mut s, "object.invoke", wrong, 409, 3)["code"],
            "not_suspended"
        );
        assert_eq!(
            invoke(&mut s, inspect("a", "get"), 3)["status"],
            "suspended"
        );

        let mut snapshot = serde_json::to_value(&s).unwrap();
        snapshot["actorInboxes"]["accounts"]["alice"]["records"]["a"]["wait_id"] = Value::Null;
        let mut s: OriginState = serde_json::from_value(snapshot).unwrap();
        at(&mut s, "object.invoke", inspect("a", "resume"), 409, 4);
    }

    #[test]
    fn an_external_suspend_only_parks_a_queued_invocation() {
        let mut s = OriginState::new("one");
        invoke(&mut s, submit("a"), 0);
        let mut suspend = inspect("a", "suspend");
        suspend["waitId"] = json!("approval");
        assert_eq!(invoke(&mut s, suspend, 1)["status"], "suspended");
        assert_eq!(invoke(&mut s, claim("add"), 2)["status"], "idle");
        let mut resume = inspect("a", "resume");
        resume["waitId"] = json!("approval");
        assert_eq!(invoke(&mut s, resume, 3)["status"], "queued");
    }

    #[test]
    fn atomic_message_validation_does_not_leave_a_partial_outbox() {
        let mut s = OriginState::new("one");
        invoke(&mut s, submit("a"), 0);
        let grant = invoke(&mut s, claim("add"), 1);
        let mut first = owner(&grant, "checkpoint");
        first["messages"] = json!([{
            "messageId":"m1", "targetName":"sink", "targetKey":"k",
            "payload":{"data":"b2s"}
        }]);
        invoke(&mut s, first, 2);
        let mut conflicting = owner(&grant, "checkpoint");
        conflicting["checkpointIndex"] = json!(1);
        conflicting["progress"] = json!({"data":"Mw"});
        conflicting["messages"] = json!([
            {"messageId":"m2", "targetName":"sink", "targetKey":"k", "payload":{"data":"b2s"}},
            {"messageId":"m1", "targetName":"other", "targetKey":"k", "payload":{"data":"b2s"}}
        ]);
        assert_eq!(
            at(&mut s, "object.invoke", conflicting, 409, 3)["code"],
            "message_conflict"
        );
        assert!(!s.actor_messages.contains_key("m2"));
    }

    #[test]
    fn steering_is_retained_until_the_next_claim_and_outbox_is_atomic() {
        let mut s = OriginState::new("one");
        invoke(&mut s, submit("a"), 0);
        let grant = invoke(&mut s, claim("add"), 1);
        let mut steer = inspect("a", "steer");
        steer["instruction"] = json!({"data":"c3RvcA"});
        steer["turnToken"] = grant["turnToken"].clone();
        assert_eq!(invoke(&mut s, steer, 2)["status"], "running");
        let mut stale_steer = inspect("a", "steer");
        stale_steer["instruction"] = json!({"data":"b2Fk"});
        stale_steer["turnToken"] = json!("stale");
        assert_eq!(
            at(&mut s, "object.invoke", stale_steer, 409, 2)["code"],
            "turn_lost"
        );
        let mut checkpoint = owner(&grant, "checkpoint");
        checkpoint["messages"] = json!([{"messageId":"m1","targetName":"sink","targetKey":"k","payload":{"data":"b2s"}}]);
        assert_eq!(invoke(&mut s, checkpoint, 3)["status"], "running");
        assert!(s.actor_messages.contains_key("m1"));
        let current = invoke(&mut s, inspect("a", "get"), 3);
        assert_eq!(current["steering"], json!({"data":"c3RvcA"}));
    }
}
