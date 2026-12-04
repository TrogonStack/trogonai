use trogonai_harness_types::ToolName;
use trogonai_harness_types::chat::{ToolCall, ToolStatus};

use super::*;

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("a non-empty call id"),
        ToolName::new("read_file").expect("a non-empty tool name"),
        "{}".to_owned(),
    )
}

fn tool_result(id: &str, content: &str) -> Message {
    Message::tool_result(
        ToolCallId::new(id).expect("a non-empty call id"),
        ToolName::new("read_file").expect("a non-empty tool name"),
        content,
        ToolStatus::Success,
    )
}

#[test]
fn prior_tool_results_exclude_the_pending_group_and_retain_newest_completed_evidence() {
    let pending = Message::assistant(None, vec![call("pending")]);
    let messages = [
        tool_result("t-read", "FIRST_RESULT"),
        Message::assistant(Some("ASSISTANT_PROSE_SENTINEL".to_owned()), Vec::new()),
        Message::permission_feedback("PERMISSION_FEEDBACK_SENTINEL"),
        tool_result("u-read", "NEWEST_RESULT"),
        pending,
        tool_result("later", "LATER_RESULT_SENTINEL"),
    ];
    let target = ToolCallId::new("pending").expect("a non-empty call id");

    let selected = select_prior_tool_results(&messages, &target);

    assert_eq!(selected.entries.len(), 2);
    assert_eq!(selected.entries[0].content, "FIRST_RESULT");
    assert_eq!(selected.entries[1].content, "NEWEST_RESULT");
    assert!(!selected.older_entries_omitted);
}

#[test]
fn prior_tool_result_selection_is_entry_bounded_and_keeps_the_newest_window() {
    let mut messages: Vec<Message> = (0..20)
        .map(|index| tool_result(&format!("call-{index}"), &format!("result-{index}")))
        .collect();
    messages.push(Message::assistant(None, vec![call("pending")]));
    let target = ToolCallId::new("pending").expect("a non-empty call id");

    let selected = select_prior_tool_results(&messages, &target);

    assert_eq!(selected.entries.len(), MAX_PRIOR_TOOL_RESULT_ENTRIES);
    assert_eq!(selected.entries[0].content, "result-4");
    assert_eq!(selected.entries[MAX_PRIOR_TOOL_RESULT_ENTRIES - 1].content, "result-19");
    assert!(selected.older_entries_omitted);
}
