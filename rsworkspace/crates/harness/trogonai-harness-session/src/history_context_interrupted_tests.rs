use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::InterruptedHistoryTurn;
use trogonai_harness_types::id::ToolName;

use super::*;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("the test names a tool")
}

fn stopped(assistant: Option<&str>, completed: &[&str]) -> InterruptedHistoryTurn {
    let mut turn = InterruptedHistoryTurn::cancelled(UserTurn::new("do the thing"));
    turn.assistant = assistant.map(ToOwned::to_owned);
    turn.completed_tool_names = completed.iter().map(|name| tool(name)).collect();
    turn
}

#[test]
fn a_turn_that_neither_spoke_nor_finished_a_call_is_quoted_as_nothing() {
    assert_eq!(format_interrupted_assistant_tool_content(&stopped(None, &[])), None);
    assert_eq!(format_interrupted_assistant_tool_content(&stopped(Some(""), &[])), None);
}

#[test]
fn a_turn_that_only_spoke_is_quoted_as_what_it_said() {
    assert_eq!(
        format_interrupted_assistant_tool_content(&stopped(Some("looking now"), &[])),
        Some("looking now".to_owned())
    );
}

#[test]
fn a_turn_that_only_ran_calls_is_quoted_as_the_calls() {
    assert_eq!(
        format_interrupted_assistant_tool_content(&stopped(None, &["read"])),
        Some("Interrupted by user after completing 1 tool call: read.".to_owned())
    );
}

#[test]
fn a_turn_that_did_both_is_quoted_as_both() {
    assert_eq!(
        format_interrupted_assistant_tool_content(&stopped(Some("looking now"), &["read"])),
        Some("looking now\n\nInterrupted by user after completing 1 tool call: read.".to_owned())
    );
}

#[test]
fn a_closed_message_for_a_turn_that_said_nothing_still_says_it_stopped() {
    assert_eq!(
        format_interrupted_assistant_closed_content(&stopped(None, &[])),
        INTERRUPTED_BEFORE_COMPLETION_OUTPUT
    );
}

#[test]
fn a_closed_message_keeps_what_was_said_and_notes_it_never_finished() {
    assert_eq!(
        format_interrupted_assistant_closed_content(&stopped(Some("looking now"), &[])),
        format!("looking now\n\n{INTERRUPTED_BEFORE_COMPLETION_OUTPUT}")
    );
}

#[test]
fn a_closed_message_prefers_the_calls_that_finished() {
    assert_eq!(
        format_interrupted_assistant_closed_content(&stopped(Some("looking now"), &["read"])),
        "looking now\n\nInterrupted by user after completing 1 tool call: read."
    );
}
