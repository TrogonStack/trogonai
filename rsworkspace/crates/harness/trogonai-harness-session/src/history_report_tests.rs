use super::*;
use trogonai_harness_types::execution::{FileEvidence, FileEvidenceAction, ToolExecutionStep};
use trogonai_harness_types::history::{
    AssistantHistoryTurn, CancellationOrigin, CompactedSummaryHistoryTurn, InterruptedHistoryTurn,
    InterruptedTerminalReason,
};
use trogonai_harness_types::id::{ToolCallId, ToolName};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};

fn call_id(raw: &str) -> ToolCallId {
    ToolCallId::new(raw).expect("a call id")
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

fn text_of(turn: &HistoryTurn) -> String {
    let mut out = String::new();
    write_history_turn_text(&mut out, turn);
    out
}

fn json_of(turn: &HistoryTurn) -> String {
    serde_json::to_string(&history_turn_report_json(turn)).expect("a turn always renders")
}

fn ran_one_command() -> ExecutionMemory {
    ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: Some("checking".to_owned()),
            tool_calls: vec![ToolCall::local(
                call_id("c1"),
                tool("run_command"),
                r#"{"command":"ls"}"#.to_owned(),
            )],
            tool_results: vec![PersistedToolResult::new(
                call_id("c1"),
                tool("run_command"),
                PersistedToolStatus::Success,
                "README.md",
            )],
            ..ToolExecutionStep::default()
        }],
        files: vec![FileEvidence {
            path: "README.md".to_owned(),
            new_path: None,
            call: call_id("c1"),
            tool_name: tool("run_command"),
            action: FileEvidenceAction::Read,
            status: PersistedToolStatus::Success,
            model_view_covers_full_file: true,
            stale: false,
        }],
        ..ExecutionMemory::default()
    }
}

#[test]
fn a_turn_the_model_answered_reads_as_the_question_the_work_and_the_answer() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: UserTurn::new("what is here"),
        assistant: "a readme".to_owned(),
        execution: ran_one_command(),
        provider_replay: None,
    }));

    assert_eq!(
        text_of(&turn),
        "[user]\n\
             what is here\n\
             [execution]\n\
             assistant:\n\
             checking\n\
             tool_call: c1 run_command\n\
             arguments:\n\
             {\"command\":\"ls\"}\n\
             tool_result: c1 run_command success\n\
             output:\n\
             README.md\n\
             file: read success README.md\n\
             [assistant]\n\
             a readme\n"
    );
}

#[test]
fn a_turn_that_did_nothing_but_answer_says_nothing_about_work() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("hello"),
        "hello back",
    )));

    assert_eq!(
        text_of(&turn),
        "[user]\nhello\n[assistant]\nhello back\n",
        "an empty execution is left out entirely rather than written as a bare heading"
    );
}

#[test]
fn a_turn_with_nothing_typed_in_it_still_shows_a_heading_that_leads_somewhere() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(""), "")));

    assert_eq!(text_of(&turn), "[user]\n(empty)\n[assistant]\n(empty)\n");
}

#[test]
fn text_that_already_ends_a_line_does_not_get_a_second_one() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("ends with a newline\n"),
        "so does this\n",
    )));

    assert_eq!(
        text_of(&turn),
        "[user]\nends with a newline\n[assistant]\nso does this\n"
    );
}

#[test]
fn what_a_person_attached_is_listed_under_a_count_of_it() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("look at this").with_images(vec![ImageAttachment {
            id: 1,
            path: "images/one.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        }]),
        "a screenshot",
    )));

    assert!(text_of(&turn).contains("[images] 1\n - images/one.png (image/png)\n"));
    assert!(json_of(&turn).contains(r#""images":[{"path":"images/one.png","media_type":"image/png"}]"#));
}

#[test]
fn a_compacted_turn_reports_what_it_replaced_before_what_it_says() {
    let turn = HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("we set up the repo", 12, 2));

    assert_eq!(
        text_of(&turn),
        "[compacted] removed_turns=12 compactions=2\nwe set up the repo\n"
    );
    assert_eq!(
        json_of(&turn),
        r#"{"kind":"compacted_summary","summary":"we set up the repo","removed_turn_count":12,"compaction_count":2}"#
    );
}

#[test]
fn an_interrupted_turn_names_the_call_that_was_running_and_the_ones_that_finished() {
    let turn = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
        definition: None,
        user: UserTurn::new("build it"),
        assistant: Some("working".to_owned()),
        tool_call: Some(ToolCall::local(
            call_id("c9"),
            tool("run_command"),
            r#"{"command":"make"}"#.to_owned(),
        )),
        completed_tool_names: vec![tool("read_file"), tool("list_files")],
        execution: ExecutionMemory::default(),
        cancelled_command: None,
        terminal_reason: InterruptedTerminalReason::Cancelled,
        cancellation_origin: CancellationOrigin::Turn,
    }));

    assert_eq!(
        text_of(&turn),
        "[user]\n\
             build it\n\
             [assistant]\n\
             working\n\
             [interrupted]\n\
             tool_call_id: c9\n\
             tool_name: run_command\n\
             completed_tools: read_file, list_files\n"
    );
    assert_eq!(
        json_of(&turn),
        r#"{"kind":"interrupted","user":{"text":"build it","images":[]},"assistant":"working","tool_call":{"id":"c9","name":"run_command","arguments_json":"{\"command\":\"make\"}"},"completed_tool_names":["read_file","list_files"]}"#
    );
}

#[test]
fn an_interrupted_turn_with_nothing_in_flight_says_so_rather_than_leaving_a_gap() {
    let turn = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new("never mind"))));

    assert_eq!(text_of(&turn), "[user]\nnever mind\n[interrupted]\ntool: (none)\n");
    assert_eq!(
        json_of(&turn),
        r#"{"kind":"interrupted","user":{"text":"never mind","images":[]},"assistant":null,"tool_call":null,"completed_tool_names":[]}"#
    );
}

#[test]
fn why_a_turn_stopped_is_part_of_the_record_and_not_part_of_the_report() {
    let turn = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn {
        terminal_reason: InterruptedTerminalReason::Failed,
        ..InterruptedHistoryTurn::cancelled(UserTurn::new("build it"))
    }));

    assert!(!json_of(&turn).contains("terminal_reason"));
}

#[test]
fn a_turn_that_answered_carries_its_work_even_when_there_was_none_of_it() {
    let answered = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
        UserTurn::new("hello"),
        "hello back",
    )));
    let stopped = HistoryTurn::Interrupted(Box::new(InterruptedHistoryTurn::cancelled(UserTurn::new("hello"))));

    assert!(
        json_of(&answered).contains(r#""execution":"#),
        "an answered turn always carries the field"
    );
    assert!(
        !json_of(&stopped).contains(r#""execution":"#),
        "and a stopped one carries it only when there was something to carry"
    );
}
