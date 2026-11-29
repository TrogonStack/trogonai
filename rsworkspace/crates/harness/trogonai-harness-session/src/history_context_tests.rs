use trogonai_harness_types::execution::FileEvidenceAction;
use trogonai_harness_types::id::ToolCallId;

use super::*;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("the test names a tool")
}

fn call(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("the test names a call")
}

#[test]
fn a_summary_is_wrapped_in_what_to_do_with_it() {
    let message = format_compacted_continuation_message("they asked for a plan");
    assert!(message.starts_with("This session is being continued"));
    assert!(message.contains("they asked for a plan"));
    assert!(message.ends_with("Resume directly."));
}

#[test]
fn file_evidence_names_every_field_that_applies_and_no_others() {
    let files = vec![
        FileEvidence::new("src/lib.rs", call("q-call"), tool("read"), FileEvidenceAction::Read).showing_whole_file(),
        FileEvidence::new("old.txt", call("z-call"), tool("move"), FileEvidenceAction::Rename)
            .moved_to("new.txt")
            .failed(),
    ];
    let context = format_execution_file_context(&files);
    assert!(context.contains("\n- action=read status=success path=src/lib.rs model_view=full tool=read"));
    assert!(context.contains("\n- action=rename status=failure path=old.txt new_path=new.txt tool=move"));
    assert!(!context.contains("stale=true"));
}

#[test]
fn one_finished_call_is_counted_in_the_singular() {
    assert_eq!(
        format_completed_tool_summary(&[tool("read")]),
        "Interrupted by user after completing 1 tool call: read."
    );
}

#[test]
fn several_finished_calls_are_listed_in_the_order_they_ran() {
    assert_eq!(
        format_completed_tool_summary(&[tool("read"), tool("edit"), tool("bash")]),
        "Interrupted by user after completing 3 tool calls: read, edit, bash."
    );
}

#[test]
fn no_finished_calls_still_says_how_many_there_were() {
    assert_eq!(
        format_completed_tool_summary(&[]),
        "Interrupted by user after completing 0 tool calls: ."
    );
}
