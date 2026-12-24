use super::*;

#[test]
fn legacy_lookup_needs_the_assistant_message_that_issued_the_call() {
    let calls = [LegacyTerminalCall {
        assistant_index: 2,
        id: "t1",
        action: "exec",
        mapped: true,
    }];
    assert_eq!(find_legacy_terminal_call(&calls, Some(2), "t1"), Some(calls[0]));
    assert_eq!(find_legacy_terminal_call(&calls, None, "t1"), None);
    assert_eq!(find_legacy_terminal_call(&calls, Some(2), "missing"), None);
    assert_eq!(find_legacy_terminal_call(&calls, Some(1), "t1"), None);
}

#[test]
fn subagent_lookup_matches_on_owner_and_id() {
    let calls = [SubagentHistoryCall {
        assistant_index: 4,
        id: "s9",
        action: "create",
        disposition: SubagentHistoryDisposition::Inert,
    }];
    assert_eq!(find_subagent_history_call(&calls, Some(4), "s9"), Some(calls[0]));
    assert_eq!(find_subagent_history_call(&calls, Some(4), "other"), None);
}
