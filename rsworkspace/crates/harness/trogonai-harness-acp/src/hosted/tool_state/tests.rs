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
    assert!(state.dispatch(&first.id, "send"));
    assert!(state.settle(&first.id, false, false));
    state.begin_batch(&[first.clone(), second.clone(), second.clone()], &HashSet::new());
    assert!(!state.eligible(&first.id));
    assert!(!state.eligible(&second.id));
    assert!(!state.dispatch(&first.id, "send"));
    assert!(!state.dispatch(&second.id, "send"));
    assert!(state.error().is_none());
}

#[test]
fn a_missing_result_cannot_be_overwritten_by_a_sibling_or_a_later_batch() {
    let state = ToolState::default();
    let first = action("first");
    let second = action("second");
    state.begin_batch(&[first.clone(), second.clone()], &HashSet::new());
    assert!(!state.dispatch(&first.id, "other"));
    assert!(state.dispatch(&first.id, "send"));
    assert!(!state.dispatch(&second.id, "send"));
    assert!(!state.settle(&second.id, false, true));
    state.deny(&first.id);
    state.supersede();
    state.begin_batch(&[action("other")], &HashSet::new());
    assert!(state.blocked());
    assert!(matches!(
        state.error().and_then(|error| error.data),
        Some(ErrorData::ToolOutcomeUnknown { tool_call_id, .. }) if tool_call_id == "first"
    ));
}
