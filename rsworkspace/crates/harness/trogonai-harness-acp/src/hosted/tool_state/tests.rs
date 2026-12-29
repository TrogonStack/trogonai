use super::*;

fn action(id: &'static str) -> ToolCall {
    ToolCall::local(ToolCallId::from_static(id), ToolName::from_static("send"), "{}".into())
}

#[test]
fn repeated_id_cannot_open_another_dispatch_across_batches() {
    let state = ToolState::default();
    let first = action("first");
    let second = action("second");
    state.begin_batch(std::slice::from_ref(&first), &HashSet::new());
    state
        .dispatch(&first.id, &first.name)
        .expect("dispatch")
        .settle(false, false);
    state.begin_batch(&[first.clone(), second.clone(), second.clone()], &HashSet::new());
    assert!(!state.eligible(&first.id));
    assert!(!state.eligible(&second.id));
    assert!(state.dispatch(&first.id, &first.name).is_none());
    assert!(state.dispatch(&second.id, &second.name).is_none());
    assert!(state.error().is_none());
}

#[test]
fn a_missing_result_cannot_be_overwritten_by_a_sibling_or_a_later_batch() {
    let state = ToolState::default();
    let first = action("first");
    let second = action("second");
    state.begin_batch(&[first.clone(), second.clone()], &HashSet::new());
    assert!(state.dispatch(&first.id, &ToolName::from_static("other")).is_none());
    let pending = state.dispatch(&first.id, &first.name).expect("dispatch");
    assert!(state.dispatch(&second.id, &second.name).is_none());
    drop(pending);
    state.deny(&first.id);
    state.supersede();
    state.begin_batch(&[action("other")], &HashSet::new());
    assert!(state.blocked());
    assert!(matches!(
        state.error().and_then(|error| error.data),
        Some(ErrorData::ToolOutcomeUnknown { tool_call_id, .. }) if tool_call_id == "first"
    ));
}

fn read(id: &'static str) -> ToolCall {
    ToolCall::local(
        ToolCallId::from_static(id),
        ToolName::from_static("lookup"),
        "{}".into(),
    )
}

fn reads_and_writes() -> ToolState {
    let tools =
        trogonai_harness_tooling::host_tool_runtime::HostToolRuntime::parse_hosted_manifest(&serde_json::json!([
            {"name": "lookup", "description": "Lookup", "inputSchema": {"type":"object"},
             "executionPolicy": {"effect":"read_only","replay":"never","concurrency":{"boundedRead":2}}},
            {"name": "send", "description": "Send", "inputSchema": {"type":"object"},
             "executionPolicy": {"effect":"write","replay":"idempotent"}}
        ]))
        .expect("hosted tools");
    ToolState::new(&tools)
}

#[test]
fn overlapping_reads_obey_capacity_and_the_intervening_write_fence() {
    let state = reads_and_writes();
    let calls = [read("one"), read("two"), read("three"), action("write"), read("after")];
    state.begin_batch(&calls, &HashSet::new());
    let dispatch = |index: usize| state.dispatch(&calls[index].id, &calls[index].name);
    let one = dispatch(0).expect("one");
    assert!(state.blocked());
    assert!(!state.restricted(&calls[1].name));
    assert!(state.restricted(&calls[3].name));
    assert!(dispatch(0).is_none());
    assert!(dispatch(3).is_none());
    assert!(dispatch(4).is_none());
    let two = dispatch(1).expect("two");
    assert!(dispatch(2).is_none());
    two.settle(true, false);
    dispatch(2).expect("three").settle(false, false);
    one.settle(false, false);
    let write = dispatch(3).expect("write");
    assert!(dispatch(4).is_none());
    write.settle(false, false);
    dispatch(4).expect("after").settle(false, true);
    assert!(!state.blocked());
    assert_eq!(state.batches()[0][1]["outcome"], "failed");
    assert_eq!(state.batches()[0][4]["outcome"], "terminal");
}

#[test]
fn dropped_read_blocks_dispatch_but_an_already_running_sibling_can_still_settle() {
    let state = reads_and_writes();
    let calls = [read("one"), read("two"), read("three")];
    state.begin_batch(&calls, &HashSet::new());
    let dispatch = |index: usize| state.dispatch(&calls[index].id, &calls[index].name);
    let one = dispatch(0).expect("one");
    let two = dispatch(1).expect("two");
    drop(two);
    assert!(state.restricted(&calls[2].name));
    assert!(dispatch(2).is_none());
    one.settle(false, false);
    assert!(dispatch(2).is_none());
    assert!(state.blocked());
    let data = state.error().expect("unresolved").data.expect("data").to_value();
    assert_eq!(data["toolCallId"], "two");
    assert_eq!(data["toolBatches"][0][0]["outcome"], "succeeded");
    assert_eq!(data["toolBatches"][0][1]["outcome"], "unknown");
    assert_eq!(data["toolBatches"][0][2]["outcome"], "not_dispatched");
}
