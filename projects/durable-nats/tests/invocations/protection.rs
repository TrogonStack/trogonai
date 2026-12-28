use super::*;

fn protected(alias: &str) -> Value {
    json!({"headers":{"durable-nats:key-alias":alias},"data":"sealed"})
}

fn protected_submit(id: &str) -> Value {
    let mut request = submit(id);
    request["input"] = protected("first");
    request
}

fn denied(state: &mut OriginState, kind: &str, request: Value) {
    let before = serde_json::to_value(&*state).unwrap();
    assert_eq!(
        at(state, kind, request, 409, 10)["code"],
        "state_protection_conflict"
    );
    assert_eq!(serde_json::to_value(state).unwrap(), before);
}

#[test]
fn protected_actor_excludes_clear_views_writers_and_turns_across_reload() {
    let mut state = OriginState::new("one");
    invoke(&mut state, protected_submit("a"), 0);
    denied(&mut state, "object.turn", waiter("enqueue", "w"));
    denied(&mut state, "object.invoke", submit("b"));
    let grant = invoke(&mut state, claim("add"), 10);
    denied(&mut state, "object.invoke", owner(&grant, "checkpoint"));
    let mut checkpoint = owner(&grant, "checkpoint");
    checkpoint["state"] = protected("first");
    invoke(&mut state, checkpoint, 10);
    denied(&mut state, "object.get", address());
    let mut complete = owner(&grant, "complete");
    complete["checkpointIndex"] = json!(1);
    complete["state"] = protected("rotated");
    invoke(&mut state, complete, 10);

    let mut state = serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
    denied(&mut state, "object.get", address());
    denied(&mut state, "object.turn", acquire());
    denied(&mut state, "object.turn", waiter("enqueue", "w"));
    denied(&mut state, "object.commit", write(2, "Mw"));
    denied(&mut state, "object.invoke", submit("b"));
    invoke(&mut state, protected_submit("b"), 11);
    assert_eq!(
        invoke(&mut state, claim("add"), 12)["state"],
        protected("rotated")
    );
}

#[test]
fn protected_actor_cannot_take_over_a_clear_turn_or_existing_state() {
    let mut state = OriginState::new("one");
    let mut sealed = write(0, "Mw");
    sealed["state"] = protected("first");
    denied(&mut state, "object.commit", sealed);
    let lease = at(&mut state, "object.turn", acquire(), 200, 0);
    denied(&mut state, "object.invoke", protected_submit("a"));
    at(&mut state, "object.turn", waiter("enqueue", "next"), 200, 1);
    at(
        &mut state,
        "object.turn",
        release(&lease["turnToken"]),
        200,
        2,
    );
    denied(&mut state, "object.invoke", protected_submit("a"));
    at(
        &mut state,
        "object.turn",
        waiter("withdraw", "next"),
        200,
        3,
    );
    at(&mut state, "object.commit", command(), 200, 4);
    denied(&mut state, "object.invoke", protected_submit("a"));
    invoke(&mut state, submit("a"), 10);
    let grant = invoke(&mut state, claim("add"), 10);
    let mut complete = owner(&grant, "complete");
    complete["state"] = protected("first");
    denied(&mut state, "object.invoke", complete);
    invoke(&mut state, owner(&grant, "complete"), 11);
    assert_eq!(call(&mut state, "object.get", address(), 200)["version"], 2);
}

#[test]
fn expired_final_attempt_releases_the_format_when_no_state_was_written() {
    let mut state = OriginState::new("one");
    let mut request = protected_submit("a");
    request["maxAttempts"] = json!(1);
    invoke(&mut state, request.clone(), 0);
    invoke(&mut state, claim("add"), 1);
    denied(&mut state, "object.invoke", submit("b"));
    assert_eq!(invoke(&mut state, submit("b"), 1001)["sequence"], 2);
    assert_eq!(invoke(&mut state, request, 1002)["status"], "failed");
    assert_eq!(invoke(&mut state, claim("add"), 1003)["invocationId"], "b");
}

#[test]
fn incompatible_message_recipients_reject_the_entire_checkpoint() {
    let mut state = OriginState::new("one");
    let mut clear = write(0, "Mw");
    clear["key"] = json!("bob");
    call(&mut state, "object.commit", clear, 200);
    invoke(&mut state, protected_submit("a"), 0);
    let grant = invoke(&mut state, claim("add"), 1);
    let message = json!({"messageId":"m","targetName":"accounts","targetKey":"bob",
                         "payload":protected("first")});
    let mut send = inspect("a", "send");
    send.as_object_mut()
        .unwrap()
        .extend(message.as_object().unwrap().clone());
    denied(&mut state, "object.invoke", send);
    let mut checkpoint = owner(&grant, "checkpoint");
    checkpoint["state"] = protected("first");
    checkpoint["messages"] = json!([
        {"messageId":"n","targetName":"accounts","targetKey":"other","payload":protected("first")},
        message
    ]);
    denied(&mut state, "object.invoke", checkpoint.clone());
    checkpoint["messages"][1]["targetKey"] = json!("other");
    checkpoint["messages"][1]["payload"] = json!({"data":"Mw"});
    denied(&mut state, "object.invoke", checkpoint);
}
