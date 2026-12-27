use super::*;

fn reload(origin: &OriginState) -> OriginState {
    serde_json::from_slice(&serde_json::to_vec(origin).unwrap()).unwrap()
}

fn page() -> Value {
    json!({"name":"accounts","key":"alice","action":"inspect"})
}

fn child(id: &str) -> Value {
    let mut request = submit(id);
    request["key"] = json!("refunds");
    request["method"] = json!("pay");
    request
}

fn wait(parent: &Value, key: &str, id: &str) -> Value {
    let mut data = owner(parent, "waitchild");
    data["targetName"] = json!("accounts");
    data["targetKey"] = json!(key);
    data["childInvocationId"] = json!(id);
    data
}

fn setup() -> (OriginState, Value) {
    let mut s = OriginState::new("one");
    invoke(&mut s, submit("first"), 0);
    invoke(&mut s, submit("next"), 1);
    let grant = invoke(&mut s, claim("add"), 2);
    (s, grant)
}

#[test]
fn waiting_for_a_child_keeps_fifo_and_continues_the_attempt_on_either_side_of_the_race() {
    for early in [true, false] {
        let (mut s, grant) = setup();
        invoke(&mut s, child("refund"), 3);
        let worker = invoke(&mut s, claim("pay"), 4);
        if early {
            invoke(&mut s, owner(&worker, "complete"), 5);
        }
        let result = invoke(&mut s, wait(&grant, "refunds", "refund"), 6);
        let mut s = reload(&s);
        if early {
            assert_eq!(result["status"], "queued");
        } else {
            assert_eq!(result["status"], "suspended");
            assert_eq!(
                result["child"],
                json!({"name":"accounts","key":"refunds","invocationId":"refund"})
            );
            assert_eq!(
                invoke(&mut s, page(), 7)["entries"][0]["child"],
                result["child"]
            );
            let mut resume = inspect("first", "resume");
            resume["waitId"] = json!("refund");
            assert_eq!(
                at(&mut s, "object.invoke", resume, 409, 8)["code"],
                "not_suspended"
            );
            assert_eq!(invoke(&mut s, claim("add"), 9)["status"], "idle");
            invoke(&mut s, owner(&worker, "complete"), 10);
        }
        let mut s = reload(&s);
        let resumed = invoke(&mut s, claim("add"), 11);
        assert_eq!(resumed["invocationId"], "first");
        assert_eq!(resumed["attempt"], 1);
        assert!(resumed.get("child").is_none());
        at(&mut s, "object.invoke", owner(&grant, "complete"), 409, 12);
        assert_eq!(
            invoke(&mut s, child("refund"), 13)["result"],
            json!({"data":"Mw"})
        );
        invoke(&mut s, owner(&resumed, "complete"), 14);
        assert_eq!(invoke(&mut s, claim("add"), 15)["invocationId"], "next");
    }
}

#[test]
fn a_crash_after_dispatch_recovers_one_child_and_its_expired_final_attempt_wakes_the_parent() {
    let (mut s, stale) = setup();
    let mut request = child("refund");
    request["maxAttempts"] = json!(1);
    let accepted = invoke(&mut s, request.clone(), 3);
    let mut s = reload(&s);
    let grant = invoke(&mut s, claim("add"), 1002);
    assert_eq!(grant["attempt"], 2);
    assert_eq!(invoke(&mut s, request.clone(), 1003), accepted);
    at(
        &mut s,
        "object.invoke",
        wait(&stale, "refunds", "refund"),
        409,
        1004,
    );
    invoke(&mut s, wait(&grant, "refunds", "refund"), 1005);
    invoke(&mut s, claim("pay"), 1006);
    let mut s = reload(&s);
    assert_eq!(invoke(&mut s, claim("add"), 2005)["status"], "idle");
    assert_eq!(invoke(&mut s, claim("add"), 2006)["attempt"], 2);
    assert_eq!(invoke(&mut s, request, 2007)["status"], "failed");
}

#[test]
fn cancellation_or_failure_wakes_the_parent_but_a_late_result_cannot_revive_it() {
    for outcome in ["cancel", "fail", "complete"] {
        let (mut s, grant) = setup();
        invoke(&mut s, child("refund"), 3);
        invoke(&mut s, wait(&grant, "refunds", "refund"), 4);
        let worker = invoke(&mut s, claim("pay"), 5);
        let mut result = match outcome {
            "cancel" => {
                json!({"action":"cancel","name":"accounts","key":"refunds","invocationId":"refund"})
            }
            "fail" => owner(&worker, "fail"),
            _ => {
                invoke(&mut s, inspect("first", "cancel"), 6);
                owner(&worker, "complete")
            }
        };
        if outcome == "fail" {
            result["retryable"] = json!(false);
        }
        invoke(&mut s, result, 7);
        let mut s = reload(&s);
        if outcome == "complete" {
            assert_eq!(
                invoke(&mut s, inspect("first", "get"), 8)["status"],
                "cancelled"
            );
            assert_eq!(invoke(&mut s, claim("add"), 9)["invocationId"], "next");
        } else {
            assert_eq!(invoke(&mut s, claim("add"), 9)["invocationId"], "first");
        }
    }
}

#[test]
fn child_waits_reject_missing_children_and_cycles_through_fifo_heads() {
    let (mut s, grant) = setup();
    at(
        &mut s,
        "object.invoke",
        wait(&grant, "refunds", "missing"),
        404,
        3,
    );
    for id in ["first", "next"] {
        assert_eq!(
            at(&mut s, "object.invoke", wait(&grant, "alice", id), 409, 4)["code"],
            "child_cycle"
        );
    }
    invoke(&mut s, child("refund"), 5);
    invoke(&mut s, child("later"), 5);
    let other = invoke(&mut s, claim("pay"), 6);
    invoke(&mut s, wait(&grant, "refunds", "later"), 7);
    assert_eq!(
        at(
            &mut s,
            "object.invoke",
            wait(&other, "alice", "next"),
            409,
            8
        )["code"],
        "child_cycle"
    );
    invoke(&mut s, owner(&other, "complete"), 9);
    assert_eq!(invoke(&mut s, claim("add"), 10)["status"], "idle");
    let last = invoke(&mut s, claim("pay"), 11);
    invoke(&mut s, owner(&last, "complete"), 12);
    assert_eq!(invoke(&mut s, claim("add"), 13)["invocationId"], "first");
}

fn enqueue(id: &str) -> Value {
    let mut request = inspect("first", "enqueueinstruction");
    request["instructionId"] = json!(id);
    request["instruction"] = json!({"data":"YQ"});
    request
}

fn commit(grant: &Value, action: &str, through: u32) -> Value {
    let mut request = owner(grant, action);
    request["ackSteeringThrough"] = json!(through);
    request
}

#[test]
fn steering_replays_until_an_atomic_checkpoint_and_fences_stale_or_unread_acks() {
    let (mut s, grant) = setup();
    invoke(&mut s, enqueue("a"), 3);
    invoke(&mut s, enqueue("a"), 4);
    let read = owner(&grant, "readsteering");
    assert_eq!(
        invoke(&mut s, read.clone(), 5)["instructions"],
        json!([
            {"sequence":1,"instructionId":"a","instruction":{"data":"YQ"}}
        ])
    );
    invoke(&mut s, enqueue("b"), 6);
    assert_eq!(
        at(
            &mut s,
            "object.invoke",
            commit(&grant, "checkpoint", 2),
            409,
            7
        )["code"],
        "invalid_ack"
    );
    let mut s = reload(&s);
    let replacement = invoke(&mut s, claim("add"), 1002);
    at(&mut s, "object.invoke", read, 409, 1003);
    at(
        &mut s,
        "object.invoke",
        commit(&grant, "checkpoint", 1),
        409,
        1003,
    );
    at(
        &mut s,
        "object.invoke",
        commit(&replacement, "checkpoint", 1),
        409,
        1004,
    );
    let read = owner(&replacement, "readsteering");
    assert_eq!(
        invoke(&mut s, read.clone(), 1005)["instructions"],
        json!([
            {"sequence":1,"instructionId":"a","instruction":{"data":"YQ"}},
            {"sequence":2,"instructionId":"b","instruction":{"data":"YQ"}}
        ])
    );
    invoke(&mut s, commit(&replacement, "checkpoint", 1), 1006);
    let mut conflict = enqueue("a");
    conflict["instruction"]["data"] = json!("Yg");
    assert_eq!(
        at(&mut s, "object.invoke", conflict, 409, 1007)["code"],
        "instruction_conflict"
    );
    invoke(&mut s, enqueue("a"), 1008);
    let mut s = reload(&s);
    let last = invoke(&mut s, claim("add"), 2002);
    assert_eq!(last["invocationId"], "first");
    assert_eq!(last["checkpointIndex"], 1);
    assert_eq!(
        invoke(&mut s, owner(&last, "readsteering"), 2003)["instructions"],
        json!([
            {"sequence":2,"instructionId":"b","instruction":{"data":"YQ"}}
        ])
    );
    invoke(&mut s, commit(&last, "complete", 2), 2004);
    assert_eq!(invoke(&mut s, enqueue("b"), 2005)["status"], "succeeded");
    assert_eq!(invoke(&mut s, claim("add"), 2006)["invocationId"], "next");
}

#[test]
fn a_late_instruction_prevents_a_partial_completion_and_preserves_the_attempt() {
    let (mut s, grant) = setup();
    invoke(&mut s, enqueue("a"), 3);
    invoke(&mut s, owner(&grant, "readsteering"), 4);
    invoke(&mut s, enqueue("b"), 5);
    assert_eq!(
        at(&mut s, "object.invoke", owner(&grant, "complete"), 409, 6)["code"],
        "steering_pending"
    );
    let mut raced = commit(&grant, "complete", 1);
    raced["messages"] =
        json!([{"messageId":"note","targetName":"sink","targetKey":"k","payload":{"data":"YQ"}}]);
    assert_eq!(invoke(&mut s, raced, 7)["status"], "queued");
    assert!(s.actor_messages.is_empty());
    assert_eq!(
        call(&mut s, "object.get", address(), 200),
        json!({"version":0})
    );
    let resumed = invoke(&mut s, claim("add"), 8);
    assert_eq!(resumed["attempt"], 1);
    assert_eq!(
        invoke(&mut s, owner(&resumed, "readsteering"), 9)["instructions"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    invoke(&mut s, commit(&resumed, "checkpoint", 2), 10);
    let mut final_grant = resumed;
    final_grant["checkpointIndex"] = json!(1);
    assert_eq!(
        invoke(&mut s, commit(&final_grant, "complete", 0), 11)["status"],
        "succeeded"
    );
}

#[test]
fn inspection_returns_only_bounded_fifo_metadata_and_projects_lease_loss() {
    assert!(EngineInfo::current()
        .capabilities
        .iter()
        .any(|c| c == "object.coordination.v1"));
    let (mut s, grant) = setup();
    invoke(&mut s, owner(&grant, "checkpoint"), 3);
    invoke(&mut s, enqueue("first"), 4);
    let mut request = page();
    for limit in [0, 101] {
        request["limit"] = json!(limit);
        at(&mut s, "object.invoke", request.clone(), 400, 5);
    }
    request["limit"] = json!(1);
    let first = invoke(&mut s, request.clone(), 1002);
    assert_eq!(
        first,
        json!({
            "name":"accounts","key":"alice","status":"inspected","nextSequence":1,
            "entries":[{"invocationId":"first","sequence":1,"method":"add","status":"queued",
            "attempt":1,"maxAttempts":3,"checkpointIndex":1,"pendingInstructions":1,"leaseExpirations":1}]
        })
    );
    request["afterSequence"] = first["nextSequence"].clone();
    let last = invoke(&mut s, request, 1003);
    assert!(last.get("nextSequence").is_none());
    assert_eq!(last["entries"][0]["invocationId"], "next");
    let resumed = invoke(&mut s, claim("add"), 1004);
    let mut suspend = owner(&resumed, "suspend");
    suspend["waitId"] = json!("review");
    invoke(&mut s, suspend, 1005);
    let mut s = reload(&s);
    let entry = &invoke(&mut s, page(), 1006)["entries"][0];
    assert_eq!(entry["waitId"], "review");
    assert_eq!(entry["attempt"], 2);
}

#[test]
fn instruction_capacity_and_deduplication_survive_an_invalid_checkpoint() {
    let (mut s, grant) = setup();
    for id in 0..100 {
        let mut instruction = enqueue(&id.to_string());
        instruction["turnToken"] = grant["turnToken"].clone();
        invoke(&mut s, instruction, 3);
    }
    let mut duplicate = enqueue("1");
    duplicate["instruction"]["headers"] = json!({});
    invoke(&mut s, duplicate, 4);
    assert_eq!(
        at(&mut s, "object.invoke", enqueue("full"), 409, 5)["code"],
        "instruction_limit"
    );
    let read = owner(&grant, "readsteering");
    let batch = invoke(&mut s, read.clone(), 6);
    assert_eq!(batch["instructions"].as_array().unwrap().len(), 100);
    let mut invalid = commit(&grant, "checkpoint", 100);
    invalid["messages"] = json!([
        {"messageId":"m","targetName":"sink","targetKey":"k","payload":{"data":"YQ"}},
        {"messageId":"m","targetName":"sink","targetKey":"k","payload":{"data":"Yg"}},
    ]);
    assert_eq!(
        at(&mut s, "object.invoke", invalid, 409, 7)["code"],
        "message_conflict"
    );
    let mut s = reload(&s);
    assert_eq!(invoke(&mut s, read, 8), batch);
    invoke(&mut s, commit(&grant, "checkpoint", 100), 9);
    invoke(&mut s, enqueue("full"), 10);
    let new_grant = invoke(&mut s, claim("add"), 1002);
    let mut stale = enqueue("stale");
    stale["turnToken"] = grant["turnToken"].clone();
    assert_eq!(
        at(&mut s, "object.invoke", stale, 409, 1003)["code"],
        "turn_lost"
    );
    assert_eq!(
        invoke(&mut s, owner(&new_grant, "readsteering"), 1004)["instructions"],
        json!([
            {"sequence":101,"instructionId":"full","instruction":{"data":"YQ"}}
        ])
    );
}
