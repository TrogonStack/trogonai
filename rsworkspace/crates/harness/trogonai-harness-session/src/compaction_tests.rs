use trogonai_harness_types::chat::ToolCall;
use trogonai_harness_types::execution::{FileEvidence, FileEvidenceAction, ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, InterruptedHistoryTurn, InterruptedTerminalReason};
use trogonai_harness_types::id::{ToolCallId, ToolName};
use trogonai_harness_types::memory::ToolResultMemory;
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};

use super::*;

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("the test names a tool")
}

fn call(id: &str) -> ToolCallId {
    ToolCallId::new(id).expect("the test names a call")
}

fn said(user: &str, assistant: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user), assistant)))
}

fn worked(user: &str, execution: ExecutionMemory) -> HistoryTurn {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new(user), "on it");
    turn.execution = execution;
    HistoryTurn::Assistant(Box::new(turn))
}

fn stopped(reason: InterruptedTerminalReason) -> HistoryTurn {
    let mut turn = InterruptedHistoryTurn::cancelled(UserTurn::new("do the thing"));
    turn.terminal_reason = reason;
    HistoryTurn::Interrupted(Box::new(turn))
}

fn summary_of(history: &[HistoryTurn]) -> &CompactedSummaryHistoryTurn {
    match history.first() {
        Some(HistoryTurn::CompactedSummary(entry)) => entry,
        _ => panic!("the history should begin with a summary"),
    }
}

fn existing(summary: &str) -> CompactedSummaryHistoryTurn {
    CompactedSummaryHistoryTurn {
        summary: summary.to_owned(),
        removed_turn_count: 4,
        compaction_count: 1,
        legacy: LegacyCompactedContext::default(),
    }
}

#[test]
fn a_history_that_already_fits_is_left_where_it_is() {
    let mut history = vec![said("one", "first"), said("two", "second")];
    assert!(!compact_history(&mut history, 4));
    assert_eq!(history.len(), 2);
}

#[test]
fn no_ceiling_means_nothing_is_ever_folded_away() {
    let mut history = vec![said("one", "first"), said("two", "second")];
    assert!(!compact_history(&mut history, 0));
    assert_eq!(history.len(), 2);
}

#[test]
fn a_ceiling_too_small_for_a_summary_drops_turns_without_writing_one() {
    let mut history = vec![said("one", "first"), said("two", "second"), said("three", "x")];
    assert!(compact_history(&mut history, 1));
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].user().map(|user| user.text.as_str()), Some("three"));
}

#[test]
fn a_compaction_leaves_a_summary_and_the_most_recent_turns() {
    let mut history: Vec<HistoryTurn> = (0..6)
        .map(|index| said(&format!("ask {index}"), &format!("answer {index}")))
        .collect();
    assert!(compact_history(&mut history, 3));

    assert_eq!(history.len(), 3);
    let summary = summary_of(&history);
    assert_eq!(summary.removed_turn_count, 4);
    assert_eq!(summary.compaction_count, 1);
    assert_eq!(history[1].user().map(|user| user.text.as_str()), Some("ask 4"));
    assert_eq!(history[2].user().map(|user| user.text.as_str()), Some("ask 5"));
}

#[test]
fn a_second_compaction_counts_what_the_first_had_already_folded() {
    let mut history: Vec<HistoryTurn> = (0..6)
        .map(|index| said(&format!("ask {index}"), &format!("answer {index}")))
        .collect();
    assert!(compact_history(&mut history, 3));
    history.extend((6..10).map(|index| said(&format!("ask {index}"), &format!("answer {index}"))));
    assert!(compact_history(&mut history, 3));

    let summary = summary_of(&history);
    assert_eq!(summary.removed_turn_count, 8);
    assert_eq!(summary.compaction_count, 2);
    assert!(summary.summary.contains("- Previously compacted context:"));
}

#[test]
fn a_summary_keeps_no_record_of_what_the_user_allowed() {
    let removed = vec![said("exact request", "exact answer")];
    let summary = build_compacted_summary_turn(None, &removed);

    assert!(summary.legacy.root_user_messages.is_empty());
    assert!(!summary.legacy.root_user_messages_complete);
    assert!(summary.legacy.permission_feedback.is_empty());
    assert!(!summary.legacy.permission_feedback_complete);
}

#[test]
fn a_summary_folded_onto_another_still_keeps_no_such_record() {
    let first = build_compacted_summary_turn(None, &[said("one", "first")]);
    let second = build_compacted_summary_turn(Some(&first), &[said("two", "second")]);

    assert!(!second.legacy.root_user_messages_complete);
    assert!(!second.legacy.permission_feedback_complete);
    assert!(second.legacy.root_user_messages.is_empty());
}

#[test]
fn the_summary_names_what_was_asked_and_what_was_answered() {
    let removed = vec![said("write the report", "the report is written")];
    let summary = build_compacted_summary_turn(None, &removed).summary;

    assert!(summary.starts_with("Conversation summary:\n"));
    assert!(summary.contains("- Earlier turns compacted: 1"));
    assert!(summary.contains("- Recent user requests:\n- write the report"));
    assert!(summary.contains("- Assistant outcomes:\n- the report is written"));
}

#[test]
fn the_original_request_and_recent_guidance_share_the_user_budget() {
    let removed: Vec<HistoryTurn> = (0..8)
        .map(|index| said(&format!("ask {index}"), &format!("answer {index}")))
        .collect();
    let summary = build_compacted_summary_turn(None, &removed).summary;

    assert!(summary.contains("- ask 0"));
    assert!(summary.contains("- ask 5"));
    assert!(summary.contains("- ask 6"));
    assert!(summary.contains("- ask 7"));
    assert!(!summary.contains("- ask 1"));
    assert!(summary.contains("- answer 2"));
    assert!(!summary.contains("- answer 3"));
}

#[test]
fn a_turn_with_nothing_in_it_still_says_that_something_was_folded() {
    let removed = vec![said("", "")];
    let summary = build_compacted_summary_turn(None, &removed).summary;

    assert!(summary.contains("- Earlier conversation context compacted."));
}

#[test]
fn the_summary_says_which_files_the_tools_touched() {
    let mut execution = ExecutionMemory::default();
    execution.files.push(FileEvidence::new(
        "src/lib.rs",
        call("q-call"),
        tool("edit_file"),
        FileEvidenceAction::Edit,
    ));
    let mut stale = FileEvidence::new(
        "src/main.rs",
        call("z-call"),
        tool("read_file"),
        FileEvidenceAction::Read,
    );
    stale.stale = true;
    execution.files.push(stale);

    let summary = build_compacted_summary_turn(None, &[worked("go", execution)]).summary;

    assert!(summary.contains("- Tool execution evidence:"));
    assert!(summary.contains("- file edit: src/lib.rs"));
    assert!(summary.contains("- file read: src/main.rs, stale"));
}

#[test]
fn a_result_kept_outside_the_transcript_names_its_handle_and_a_glimpse() {
    let result = PersistedToolResult::new(call("q-call"), tool("run_command"), PersistedToolStatus::Success, "")
        .remembering(ToolResultMemory::inline(4096, 4096, true).stored("h-1", "line one\n   line two"));
    let mut execution = ExecutionMemory::default();
    execution
        .tool_steps
        .push(ToolExecutionStep::new(Vec::new(), vec![result]));

    let summary = build_compacted_summary_turn(None, &[worked("go", execution)]).summary;

    assert!(summary.contains("- run_command success handle=h-1 (4096 stored bytes) preview=line one line two"));
}

#[test]
fn a_result_kept_in_the_transcript_names_only_its_size() {
    let result = PersistedToolResult::new(
        call("q-call"),
        tool("read_file"),
        PersistedToolStatus::Failure,
        "no such file",
    );
    let mut execution = ExecutionMemory::default();
    execution
        .tool_steps
        .push(ToolExecutionStep::new(Vec::new(), vec![result]));

    let summary = build_compacted_summary_turn(None, &[worked("go", execution)]).summary;

    assert!(summary.contains("- read_file failure (12 stored bytes)"));
    assert!(!summary.contains("handle="));
}

#[test]
fn a_turn_that_stopped_early_says_so_in_the_summary() {
    let removed = vec![stopped(InterruptedTerminalReason::Failed)];
    let summary = build_compacted_summary_turn(None, &removed).summary;

    assert!(summary.contains("- Incomplete turns:"));
    let expected = interrupted_turn_notice(InterruptedTerminalReason::Failed).body;
    assert!(summary.contains(compact_line_text(&expected, SUMMARY_MAX_CHARS).as_str()));
}

#[test]
fn a_line_already_said_is_not_said_twice() {
    let repeated = "- the same line\n- the same line\n- another line";
    let summary = build_compacted_summary_turn(Some(&existing(repeated)), &[]).summary;

    assert_eq!(summary.matches("- the same line").count(), 1);
    assert!(summary.contains("- ... 1 additional line(s) omitted."));
}

#[test]
fn a_summary_stops_at_its_line_ceiling() {
    let lines: Vec<String> = (0..40).map(|index| format!("- line {index}")).collect();
    let summary = build_compacted_summary_turn(Some(&existing(&lines.join("\n"))), &[]).summary;

    assert_eq!(summary.lines().count(), SUMMARY_MAX_LINES);
    assert!(!summary.contains("additional line(s) omitted"));
}

#[test]
fn a_summary_stops_at_its_character_ceiling_and_says_how_much_it_dropped() {
    let long = "x".repeat(1300);
    let summary = build_compacted_summary_turn(Some(&existing(&long)), &[]).summary;

    assert!(summary.len() <= SUMMARY_MAX_CHARS);
    assert!(!summary.contains(&long));
    assert!(summary.contains("- ... 1 additional line(s) omitted."));
}

#[test]
fn a_small_ceiling_still_keeps_the_most_recent_turn() {
    assert_eq!(preserved_recent_turn_count(2), 1);
    assert_eq!(preserved_recent_turn_count(3), 2);
    assert_eq!(preserved_recent_turn_count(9), 4);
}

#[test]
fn budget_trimming_says_how_many_turns_it_dropped() {
    let history = vec![said("one", "first"), said("two", "second")];
    let context = format_budget_trimmed_history_context(&history, &[false, true]);

    assert!(context.starts_with("Context budget trimmed 1 older history turn(s)."));
    assert!(context.contains("Recent turns are preserved verbatim."));
    assert!(context.contains("- No tool evidence was present in trimmed turns."));
}

#[test]
fn budget_trimming_carries_a_trimmed_summary_forward() {
    let history = vec![
        HistoryTurn::CompactedSummary(existing("- what came before\n\n- and then this")),
        said("two", "second"),
    ];
    let context = format_budget_trimmed_history_context(&history, &[false, true]);

    assert!(context.contains("Preserved compacted summary from trimmed history:"));
    assert!(context.contains("- what came before"));
    assert!(context.contains("- and then this"));
}

#[test]
fn budget_trimming_says_when_a_carried_summary_was_empty() {
    let history = vec![HistoryTurn::CompactedSummary(existing("   \n  "))];
    let context = format_budget_trimmed_history_context(&history, &[false]);

    assert!(context.contains("- Compacted summary was present but empty."));
}

#[test]
fn budget_trimming_stops_after_six_pieces_of_evidence() {
    let mut execution = ExecutionMemory::default();
    for index in 0..10 {
        execution.files.push(FileEvidence::new(
            format!("src/file{index}.rs"),
            call("q-call"),
            tool("edit_file"),
            FileEvidenceAction::Edit,
        ));
    }
    let history = vec![worked("go", execution)];
    let context = format_budget_trimmed_history_context(&history, &[false]);

    assert!(context.contains("src/file5.rs"));
    assert!(!context.contains("src/file6.rs"));
}

#[test]
fn a_turn_costs_what_its_words_cost() {
    let turn = said("abcd efgh", "ijklm");
    assert_eq!(estimate_history_turn_tokens(&turn), 4);
}

#[test]
fn blank_space_between_words_costs_nothing() {
    assert_eq!(estimate_text_tokens("  \t\n  "), 0);
    assert_eq!(estimate_text_tokens("abcd    efgh"), 2);
    assert_eq!(estimate_text_tokens("abcde"), 2);
}

#[test]
fn a_summary_of_nothing_still_estimates_what_it_holds() {
    let turn = HistoryTurn::CompactedSummary(existing("abcd efgh"));
    assert_eq!(estimate_history_turn_tokens(&turn), 2);
}

#[test]
fn runs_of_blanks_collapse_into_one_space() {
    assert_eq!(compact_line_text("  a \n\t b  ", 64), "a b");
    assert_eq!(compact_line_text("   ", 64), "");
}

#[test]
fn a_long_line_is_cut_without_breaking_a_character() {
    let text = "aaéé";
    assert_eq!(compact_line_text(text, 3), "aa");
    assert_eq!(compact_line_text(text, 4), "aaé");
    assert_eq!(compact_line_text("hello world", 5), "hello");
}

#[test]
fn budget_trimming_names_the_call_behind_each_handle_and_how_to_open_it() {
    let wrapper = "{\"session_id\":null,\"state\":\"completed\",\"stdout\":\"...\"}";
    let stored = |id: &str, handle: &str| {
        PersistedToolResult::new(call(id), tool("shell"), PersistedToolStatus::Success, "")
            .remembering(ToolResultMemory::inline(9000, 9000, true).stored(handle, wrapper))
    };
    let calls = vec![
        ToolCall::local(call("c-1"), tool("shell"), r#"{"command":"./reveal"}"#.to_owned()),
        ToolCall::local(call("c-2"), tool("shell"), r#"{"command":"cat big.txt"}"#.to_owned()),
    ];
    let mut execution = ExecutionMemory::default();
    execution.tool_steps.push(ToolExecutionStep::new(
        calls,
        vec![stored("c-1", "h-1"), stored("c-2", "h-2")],
    ));
    let history = vec![worked("go", execution), said("two", "second")];

    let context = format_budget_trimmed_history_context(&history, &[false, true]);

    assert!(
        context.contains(r#"- shell success handle=h-1 (9000 stored bytes) {"command":"./reveal"} preview="#),
        "{context}"
    );
    assert!(
        context.contains(r#"- shell success handle=h-2 (9000 stored bytes) {"command":"cat big.txt"} preview="#),
        "{context}"
    );
    assert!(
        context.contains("(open a handle with read_tool_result to see that result in full):"),
        "{context}"
    );
}

#[test]
fn budget_trimming_without_handles_does_not_mention_opening_them() {
    let mut execution = ExecutionMemory::default();
    execution.files.push(FileEvidence::new(
        "src/lib.rs".to_owned(),
        call("q-call"),
        tool("edit_file"),
        FileEvidenceAction::Edit,
    ));
    let context = format_budget_trimmed_history_context(&[worked("go", execution)], &[false]);

    assert!(!context.contains("read_tool_result"), "{context}");
}

#[test]
fn a_long_carried_summary_does_not_crowd_out_the_handles_or_how_to_open_them() {
    let long_summary: Vec<String> = (0..6).map(|index| format!("- {index} {}", "x".repeat(150))).collect();
    let handle = "result-shell-381bf649-1f204cb00a3ce5a8.txt";
    let result = PersistedToolResult::new(call("c-1"), tool("shell"), PersistedToolStatus::Success, "")
        .remembering(ToolResultMemory::inline(9000, 9000, true).stored(handle, "{\"session_id\":null}"));
    let mut execution = ExecutionMemory::default();
    execution.tool_steps.push(ToolExecutionStep::new(
        vec![ToolCall::local(
            call("c-1"),
            tool("shell"),
            r#"{"command":"./reveal"}"#.to_owned(),
        )],
        vec![result],
    ));
    let history = vec![
        HistoryTurn::CompactedSummary(existing(&long_summary.join("\n"))),
        worked("go", execution),
        said("two", "second"),
    ];

    let context = format_budget_trimmed_history_context(&history, &[false, false, true]);

    assert!(context.contains(&format!("handle={handle} ")), "{context}");
    assert!(context.contains("open a handle with read_tool_result"), "{context}");
}

#[test]
fn a_carried_evidence_line_keeps_its_whole_handle_however_long_the_tool_name() {
    let name = "mcp__a_rather_long_server_name__and_an_even_longer_tool_name_here";
    let handle = format!("result-{}-1705079ba6e278c4-553514ccf082aeb9.txt", &name[..48]);
    let result = PersistedToolResult::new(call("c-1"), tool(name), PersistedToolStatus::Success, "")
        .remembering(ToolResultMemory::inline(9000, 9000, true).stored(&handle, "preview text"));
    let query = ToolCall::local(call("c-1"), tool(name), format!("{{\"query\":\"{}\"}}", "q".repeat(80)));
    let carried = format_tool_result_evidence_line(&result, Some(&query));
    let history = vec![
        HistoryTurn::CompactedSummary(existing(&format!("- Tool execution evidence:\n{carried}"))),
        said("two", "second"),
    ];

    let context = format_budget_trimmed_history_context(&history, &[false, true]);

    let whole = format!("handle={handle}");
    assert!(context.split_whitespace().any(|word| word == whole), "{context}");
}
