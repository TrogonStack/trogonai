use trogonai_harness_types::chat::{Role, ToolCall};
use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind, PersistedContextNote};
use trogonai_harness_types::context_projection::project_context_notes;
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, InterruptedHistoryTurn};
use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
use trogonai_harness_types::{ToolCallId, ToolName, ToolOutputFragment, ToolStructuredContent};

use super::*;
use crate::turn::INTERRUPTED_TOOL_OUTPUT;

fn assistant_turn(user_text: &str, assistant: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user_text), assistant)))
}

fn summary_turn(text: &str) -> HistoryTurn {
    HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(text, 3, 1))
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("the test names a call"),
        ToolName::new("bash").expect("the test names a tool"),
        "{}".to_owned(),
    )
}

fn roles(messages: &[Message]) -> Vec<Role> {
    messages.iter().map(Message::role).collect()
}

#[test]
fn a_plain_turn_becomes_what_was_asked_and_what_was_answered() {
    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[assistant_turn("hello", "hi")]);

    assert_eq!(roles(&messages), vec![Role::User, Role::Assistant]);
    assert_eq!(messages[0].content(), Some("hello"));
    assert_eq!(messages[1].content(), Some("hi"));
}

#[test]
fn a_turn_the_model_never_answered_adds_no_assistant_message() {
    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[assistant_turn("hello", "")]);
    assert_eq!(roles(&messages), vec![Role::User]);
}

#[test]
fn the_summary_a_conversation_opens_with_is_framed_as_instructions() {
    let mut messages = Vec::new();
    append_history_messages(
        &mut messages,
        &[
            summary_turn("older turns"),
            summary_turn("older still"),
            assistant_turn("now", "ok"),
        ],
    );

    assert_eq!(
        roles(&messages),
        vec![Role::System, Role::System, Role::User, Role::Assistant]
    );
}

#[test]
fn a_summary_after_the_conversation_started_is_framed_as_the_person_talking() {
    let mut messages = Vec::new();
    append_history_messages(
        &mut messages,
        &[assistant_turn("now", "ok"), summary_turn("older turns")],
    );

    assert_eq!(roles(&messages), vec![Role::User, Role::Assistant, Role::User]);
}

#[test]
fn a_turns_tool_calls_and_their_answers_are_shown_in_order() {
    let mut execution = ExecutionMemory::default();
    let mut result = PersistedToolResult::new(
        ToolCallId::new("q-call").expect("the test names a call"),
        ToolName::new("bash").expect("the test names a tool"),
        PersistedToolStatus::Success,
        "done",
    );
    result.permission_feedback = vec!["go ahead".to_owned()];
    result.memory = result.memory.carrying_output_fragments(vec![ToolOutputFragment::Json(
        ToolStructuredContent::parse(r#"{"done":true}"#).expect("a JSON value"),
    )]);
    let expected_fragments = result.memory.output_fragments().to_vec();
    execution.tool_steps.push(
        trogonai_harness_types::execution::ToolExecutionStep::new(vec![call("q-call")], vec![result])
            .said("running it"),
    );

    let mut messages = Vec::new();
    append_execution_memory_messages(&mut messages, &execution);

    assert_eq!(roles(&messages), vec![Role::Assistant, Role::Tool, Role::User]);
    assert!(messages[2].is_permission_feedback());
    let Message::ToolResult {
        memory: Some(memory), ..
    } = &messages[1]
    else {
        panic!("the recovered tool result retained its memory");
    };
    assert_eq!(memory.output_fragments(), expected_fragments);
}

fn guidance(text: &str, after_tool_steps: usize) -> PersistedContextNote {
    PersistedContextNote {
        note: ContextNote {
            kind: ContextNoteKind::RuntimeGuidance,
            sources: Vec::new(),
            text: text.to_owned(),
        },
        after_tool_steps,
    }
}

#[test]
fn a_final_status_follows_the_answer_and_leaves_the_next_user_index_intact() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("first"), "done");
    let mut status = guidance("usage for the answer", 0);
    status.note.kind = ContextNoteKind::AnswerStatus;
    let expected = status.note.render();
    turn.execution.context_notes.push(status);
    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[HistoryTurn::Assistant(Box::new(turn))]);
    messages.push(Message::user("second"));
    let (projected, current) = project_context_notes(&messages, messages.len() - 1);
    assert_eq!(current, 3);
    assert_eq!(projected[0].content(), Some("first"));
    assert_eq!(projected[1].content(), Some("done"));
    assert_eq!(projected[2].content(), Some(expected.as_str()));
    assert_eq!(projected[current].content(), Some("second"));
}

#[test]
fn a_replayed_turn_keeps_each_note_on_the_message_that_carried_it_live() {
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("run it"), "done");
    turn.execution.context_notes = vec![guidance("before any round", 0), guidance("after round one", 1)];
    for id in ["first", "second"] {
        turn.execution
            .tool_steps
            .push(trogonai_harness_types::execution::ToolExecutionStep::new(
                vec![call(id)],
                vec![PersistedToolResult::new(
                    ToolCallId::new(id).expect("the test names a call"),
                    ToolName::new("bash").expect("the test names a tool"),
                    PersistedToolStatus::Success,
                    id,
                )],
            ));
    }

    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[HistoryTurn::Assistant(Box::new(turn))]);
    let (projected, _) = project_context_notes(&messages, 0);

    assert_eq!(
        roles(&projected),
        vec![
            Role::User,
            Role::Assistant,
            Role::Tool,
            Role::Assistant,
            Role::Tool,
            Role::Assistant
        ]
    );
    let carried = |text: &str, after: usize| format!("\n\n{}", guidance(text, after).note.render());
    assert_eq!(
        projected[0].content(),
        Some(format!("run it{}", carried("before any round", 0)).as_str())
    );
    assert_eq!(
        projected[2].content(),
        Some(format!("first{}", carried("after round one", 1)).as_str())
    );
    assert_eq!(projected[4].content(), Some("second"));
}

#[test]
fn a_round_that_asked_for_nothing_is_not_shown() {
    let mut execution = ExecutionMemory::default();
    execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            Vec::new(),
            Vec::new(),
        ));

    let mut messages = Vec::new();
    append_execution_memory_messages(&mut messages, &execution);
    assert!(messages.is_empty());
}

#[test]
fn a_call_that_was_cut_off_is_answered_so_the_conversation_closes() {
    let mut entry = InterruptedHistoryTurn::cancelled(UserTurn::new("build it"));
    entry.tool_call = Some(call("q-call"));

    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[HistoryTurn::Interrupted(Box::new(entry))]);

    assert_eq!(
        roles(&messages),
        vec![Role::User, Role::Assistant, Role::Tool, Role::User]
    );
    assert_eq!(messages[2].content(), Some(INTERRUPTED_TOOL_OUTPUT));
    assert_eq!(messages[3].content(), Some(INTERRUPTED_TURN_CONTEXT));
}

#[test]
fn a_cut_off_call_the_execution_already_answers_is_shown_once() {
    let cut_off = call("q-call");
    let answer = PersistedToolResult::new(
        cut_off.id.clone(),
        cut_off.name.clone(),
        PersistedToolStatus::Failure,
        INTERRUPTED_TOOL_OUTPUT,
    );
    let mut entry = InterruptedHistoryTurn::cancelled(UserTurn::new("build it"));
    entry.tool_call = Some(cut_off.clone());
    entry
        .execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![cut_off],
            vec![answer],
        ));

    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[HistoryTurn::Interrupted(Box::new(entry))]);

    assert_eq!(
        roles(&messages),
        vec![Role::User, Role::Assistant, Role::Tool, Role::Assistant, Role::User]
    );
    assert_eq!(messages[2].content(), Some(INTERRUPTED_TOOL_OUTPUT));
    assert_eq!(
        messages
            .iter()
            .filter(|message| message.content() == Some(INTERRUPTED_TOOL_OUTPUT))
            .count(),
        1
    );
}

#[test]
fn what_the_model_said_before_a_settled_call_still_comes_before_its_answer() {
    let cut_off = call("q-call");
    let answer = PersistedToolResult::new(
        cut_off.id.clone(),
        cut_off.name.clone(),
        PersistedToolStatus::Failure,
        crate::INTERRUPTED_TOOL_OUTPUT,
    );
    let mut entry = InterruptedHistoryTurn::cancelled(UserTurn::new("build it"));
    entry.assistant = Some("Running the build now.".to_owned());
    entry.tool_call = Some(cut_off.clone());
    entry
        .execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![cut_off],
            vec![answer],
        ));
    entry.settle_answered_call();

    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[HistoryTurn::Interrupted(Box::new(entry))]);

    assert_eq!(
        roles(&messages),
        vec![Role::User, Role::Assistant, Role::Tool, Role::Assistant, Role::User]
    );
    assert_eq!(messages[1].content(), Some("Running the build now."));
    assert_eq!(messages[2].content(), Some(crate::INTERRUPTED_TOOL_OUTPUT));
    assert!(
        !messages[3]
            .content()
            .is_some_and(|text| text.contains("Running the build now."))
    );
}

#[test]
fn a_turn_that_stopped_with_nothing_in_flight_still_closes() {
    let entry = InterruptedHistoryTurn::cancelled(UserTurn::new("build it"));

    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[HistoryTurn::Interrupted(Box::new(entry))]);

    assert_eq!(roles(&messages), vec![Role::User, Role::Assistant, Role::User]);
}

#[test]
fn no_ceiling_carries_the_whole_conversation() {
    let history = vec![assistant_turn("one", "a"), assistant_turn("two", "b")];
    let mut messages = Vec::new();
    append_history_messages_budgeted(&mut messages, &history, HistoryBudget::UNLIMITED);

    assert_eq!(messages.len(), 4);
    assert_eq!(messages[0].content(), Some("one"));
}

#[test]
fn a_ceiling_nothing_exceeds_carries_the_whole_conversation() {
    let history = vec![assistant_turn("one", "a"), assistant_turn("two", "b")];
    let mut messages = Vec::new();
    append_history_messages_budgeted(&mut messages, &history, HistoryBudget::of_tokens(10_000));

    assert_eq!(roles(&messages)[0], Role::User);
    assert_eq!(messages.len(), 4);
}

#[test]
fn what_the_ceiling_left_out_is_said_before_what_it_kept() {
    let history: Vec<HistoryTurn> = (0..8)
        .map(|index| assistant_turn(&format!("question {index}"), "answered"))
        .collect();

    let mut messages = Vec::new();
    append_history_messages_budgeted(&mut messages, &history, HistoryBudget::of_tokens(6));

    assert_eq!(messages[0].role(), Role::System);
    assert!(
        messages[0]
            .content()
            .is_some_and(|text| text.contains("Context budget trimmed"))
    );
    assert_eq!(messages[1].content(), Some("question 7"));
}

#[test]
fn the_newest_turn_is_carried_however_much_it_costs() {
    let history = vec![
        assistant_turn("older", "a"),
        assistant_turn("a very long final question that no ceiling would admit", "b"),
    ];

    let mut messages = Vec::new();
    append_history_messages_budgeted(&mut messages, &history, HistoryBudget::of_tokens(1));

    assert_eq!(messages[0].role(), Role::System);
    assert_eq!(
        messages[1].content(),
        Some("a very long final question that no ceiling would admit")
    );
}

#[test]
fn a_ceiling_on_an_empty_conversation_adds_nothing() {
    let mut messages = Vec::new();
    append_history_messages_budgeted(&mut messages, &[], HistoryBudget::of_tokens(10));
    assert!(messages.is_empty());
}

#[test]
fn a_dropped_opening_summary_still_leaves_the_next_one_framed_as_instructions() {
    let history = vec![
        summary_turn("a very old summary that the ceiling will not admit at all"),
        summary_turn("newer"),
    ];

    let mut messages = Vec::new();
    append_history_messages_budgeted(&mut messages, &history, HistoryBudget::of_tokens(4));

    assert_eq!(messages[0].role(), Role::System);
    assert_eq!(messages[1].role(), Role::System);
    assert!(messages[1].content().is_some_and(|text| text.contains("newer")));
}

#[test]
fn a_settled_turns_file_evidence_follows_its_answer_so_the_turn_reads_as_it_was_sent() {
    let mut execution = ExecutionMemory::default();
    execution
        .tool_steps
        .push(trogonai_harness_types::execution::ToolExecutionStep::new(
            vec![call("read")],
            vec![PersistedToolResult::new(
                ToolCallId::new("read").expect("the test names a call"),
                ToolName::new("read_file").expect("the test names a tool"),
                PersistedToolStatus::Success,
                "enabled = true",
            )],
        ));
    execution
        .files
        .push(trogonai_harness_types::execution::FileEvidence::new(
            "flag.txt",
            ToolCallId::new("read").expect("the test names a call"),
            ToolName::new("read_file").expect("the test names a tool"),
            trogonai_harness_types::execution::FileEvidenceAction::Read,
        ));
    let mut turn = AssistantHistoryTurn::new(UserTurn::new("what does flag.txt say?"), "It is enabled.");
    turn.execution = execution;

    let mut messages = Vec::new();
    append_history_messages(&mut messages, &[HistoryTurn::Assistant(Box::new(turn))]);

    // The requests that ran this turn never carried the evidence, so it may
    // not appear between the turn's tool rounds and its answer.
    assert_eq!(
        roles(&messages),
        vec![Role::User, Role::Assistant, Role::Tool, Role::Assistant, Role::User]
    );
    assert_eq!(messages[3].content(), Some("It is enabled."));
    assert!(
        messages[4]
            .content()
            .is_some_and(|text| text.starts_with("Session file evidence"))
    );
}

#[test]
fn past_its_budget_a_growing_conversation_is_cut_once_every_several_turns() {
    let turn = |index: usize| assistant_turn(&format!("question {index:02}"), "answered");
    let cost = estimate_history_turn_tokens(&turn(0));
    let budget = HistoryBudget::of_tokens(cost * 8);
    let history: Vec<HistoryTurn> = (0..40).map(turn).collect();

    let cuts: Vec<usize> = (1..=history.len())
        .map(|len| {
            select_budgeted_history_turns(&history[..len], budget).map_or(0, |keep| {
                keep.iter().position(|kept| *kept).expect("the newest turn is kept")
            })
        })
        .collect();

    for (len, cut) in (1..=history.len()).zip(&cuts) {
        assert!(
            (len - cut) * cost <= cost * 8,
            "{len} turns kept {} past the budget",
            len - cut
        );
    }
    // Cutting only what must go would move the cut on each of the 32 turns past
    // the budget, and every move rewrites the start of the next request.
    let moves = cuts.windows(2).filter(|pair| pair[0] != pair[1]).count();
    assert!((1..=11).contains(&moves), "the cut moved {moves} times: {cuts:?}");
}
