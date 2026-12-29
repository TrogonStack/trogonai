use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep, UserTurn};
use trogonai_harness_types::history::{AssistantHistoryTurn, CompactedSummaryHistoryTurn, HistoryTurn};

use super::*;

fn answered(user: &str, assistant: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(user), assistant)))
}

#[test]
fn context_cut_keeps_only_the_suffix_after_tool_steps() {
    let history = vec![HistoryTurn::Assistant(Box::new(AssistantHistoryTurn {
        definition: None,
        user: trogonai_harness_types::UserTurn::new("request"),
        assistant: "FINAL".to_owned(),
        execution: ExecutionMemory {
            tool_steps: vec![
                ToolExecutionStep::default().said("CANDIDATE"),
                ToolExecutionStep::default().said("FINAL"),
            ],
            ..ExecutionMemory::default()
        },
        provider_replay: None,
    }))];
    let slice = context_history_range(
        &history,
        ContextHistoryCut {
            tool_steps: 1,
            ..ContextHistoryCut::default()
        },
        None,
    )
    .expect("valid cut");
    assert_eq!(slice.len(), 1);
    assert_eq!(slice[0].assistant_text(), Some("FINAL"));
    assert_eq!(slice[0].execution().expect("execution").tool_steps.len(), 1);
}

#[test]
fn a_history_shorter_than_keep_recent_has_nothing_older_to_compact() {
    let history = vec![
        answered("first MARKER-ONE", "done one"),
        answered("second MARKER-TWO", "done two"),
        answered("third MARKER-THREE", "done three"),
    ];
    assert_eq!(
        keep_recent_history_cut(&history, 20_000),
        None,
        "Pi keeps the recent region when the whole history is under keepRecentTokens"
    );
}

#[test]
fn keep_recent_drops_only_turns_older_than_the_recent_token_region() {
    let older = "word ".repeat(40);
    let recent = "keep ".repeat(40);
    let history = vec![
        answered(&format!("first {older}"), "old answer"),
        answered(&format!("second {recent}"), "recent answer"),
        answered("third MARKER-RECENT", "done three"),
    ];
    let cut = keep_recent_history_cut(&history, 12).expect("older history is past keep recent");
    assert_eq!(cut.turns, 1, "the recent region still holds the last two turns");
    assert_eq!(cut.tool_steps, 0);
    let retained = context_history_range(&history, cut, None).expect("valid cut");
    assert_eq!(retained.len(), 2);
    assert!(retained[0].user().is_some_and(|user| user.text.contains("second")));
    assert!(
        retained[1]
            .user()
            .is_some_and(|user| user.text.contains("MARKER-RECENT"))
    );
}

#[test]
fn a_previous_summary_is_not_counted_as_a_raw_turn_in_the_keep_recent_cut() {
    let older = "word ".repeat(40);
    let history = vec![
        HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("previous MEMORY-OF-ONE", 1, 1)),
        answered(&format!("second {older}"), "old answer"),
        answered("third MARKER-RECENT", "done three"),
    ];
    let cut = keep_recent_history_cut(&history, 4).expect("the last turn already fills keep recent");
    assert_eq!(cut.turns, 1, "raw turns after the summary are what the cut counts");
    let retained = context_history_range(&history, cut, None).expect("valid cut");
    assert_eq!(retained.len(), 1);
    assert!(
        retained[0]
            .user()
            .is_some_and(|user| user.text.contains("MARKER-RECENT"))
    );

    let short = vec![
        HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new("previous MEMORY-OF-ONE", 1, 1)),
        answered("second MARKER-TWO", "done two"),
        answered("third MARKER-THREE", "done three"),
    ];
    assert_eq!(
        keep_recent_history_cut(&short, 20_000),
        None,
        "a previous summary with a short tail still has nothing older to compact"
    );
}

fn noted_execution() -> ExecutionMemory {
    use trogonai_harness_types::context_note::{
        CapturedRuntimeContext, ContextNote, ContextNoteKind, PersistedContextNote,
    };
    ExecutionMemory {
        initial_runtime_context: Some(CapturedRuntimeContext {
            fixed: vec!["opening".into()],
            current: Vec::new(),
        }),
        tool_steps: vec![
            ToolExecutionStep::default().said("first"),
            ToolExecutionStep::default().said("second"),
        ],
        context_notes: ["opening", "first", "second"]
            .into_iter()
            .enumerate()
            .map(|(after_tool_steps, text)| PersistedContextNote {
                after_tool_steps,
                note: ContextNote {
                    kind: ContextNoteKind::RuntimeGuidance,
                    sources: vec![],
                    text: text.into(),
                },
            })
            .collect(),
        ..ExecutionMemory::default()
    }
}

#[test]
fn history_window_slices_both_turn_kinds_at_the_completed_step() {
    use trogonai_harness_types::history::InterruptedHistoryTurn;
    let interrupted = InterruptedHistoryTurn::cancelled(UserTurn::new("question"));
    for mut turn in [
        answered("question", "answer"),
        HistoryTurn::Interrupted(Box::new(interrupted)),
    ] {
        *turn.execution_mut().expect("execution") = noted_execution();
        let history = [turn];
        let opening = ContextHistoryCut::default();
        let cut = ContextHistoryCut {
            tool_steps: 1,
            ..opening
        };
        assert_eq!(context_history_range(&history, opening, None).expect("no cut"), history);
        let prior = context_history_range(&history, opening, Some(cut)).expect("prefix");
        let kept = context_history_range(&history, cut, None).expect("suffix");
        let prefix = prior[0].execution().expect("prefix");
        let suffix = kept[0].execution().expect("suffix");
        assert_eq!(prefix.context_notes, noted_execution().context_notes[..2]);
        assert_eq!(
            prefix.initial_runtime_context,
            noted_execution().initial_runtime_context
        );
        assert!(suffix.initial_runtime_context.is_none());
        assert_eq!(suffix.context_notes.len(), 1);
        assert_eq!(suffix.context_notes[0].note.text, "second");
        assert_eq!(suffix.context_notes[0].after_tool_steps, 1);
        let compacted = prepare_compacted_history(&history, CompactedSummaryHistoryTurn::new("summary", 1, 1), cut)
            .expect("compact");
        assert_eq!(compacted[1], kept[0]);
    }
}

#[test]
fn history_window_keeps_answer_status_with_the_reply_and_opening_notes_before_steering() {
    use trogonai_harness_types::context_note::ContextNoteKind;
    use trogonai_harness_types::execution::PersistedSteering;
    let mut turn = answered("question", "answer");
    let mut execution = noted_execution();
    let mut status = execution.context_notes[2].clone();
    status.note.kind = ContextNoteKind::AnswerStatus;
    execution.context_notes.push(status);
    execution.steering.push(PersistedSteering::new("steering", 0));
    *turn.execution_mut().expect("execution") = execution;
    let history = [turn];
    let cut = ContextHistoryCut {
        steering: 1,
        ..Default::default()
    };
    let prefix = context_history_range(&history, Default::default(), Some(cut)).expect("prefix");
    let suffix = context_history_range(&history, cut, None).expect("suffix");
    assert_eq!(prefix[0].execution().expect("opening").context_notes.len(), 1);
    let retained = suffix[0].execution().expect("suffix");
    assert!(retained.initial_runtime_context.is_none());
    assert_eq!(retained.context_notes.len(), 3);
    let end = ContextHistoryCut { tool_steps: 2, ..cut };
    let last = context_history_range(&history, end, None).expect("final reply");
    let notes = &last[0].execution().expect("final").context_notes;
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].note.kind, ContextNoteKind::AnswerStatus);
    assert_eq!(notes[0].after_tool_steps, 0);
}

#[test]
fn history_window_replacement_proves_the_retained_suffix_against_the_previous_projection() {
    let mut turn = answered("request", "answer");
    *turn.execution_mut().unwrap() = noted_execution();
    let initial = DurableHistory::new(vec![answered("older", "earlier"), turn]);
    let mut compacted = initial.clone();
    compacted
        .compact(
            CompactedSummaryHistoryTurn::new("summary", 2, 1),
            None,
            Some(ContextHistoryCut {
                turns: 1,
                tool_steps: 1,
                ..Default::default()
            }),
        )
        .unwrap();
    assert!(is_context_compaction(&initial, &compacted));
    let mut wrong_count = compacted.clone();
    let HistoryTurn::CompactedSummary(summary) = &mut wrong_count.turns_mut()[2] else {
        unreachable!();
    };
    summary.removed_turn_count = 1;
    assert!(!is_context_compaction(&initial, &wrong_count));
    let mut cursor = initial.clone();
    assert!(cursor.start_context_at(1));
    assert!(!is_context_compaction(&initial, &cursor));
    let mut edited = compacted.clone();
    edited.turns_mut()[3].execution_mut().unwrap().context_notes[0]
        .note
        .text = "replaced".into();
    assert!(!is_context_compaction(&initial, &edited));
    let mut moved = compacted.clone();
    assert!(moved.start_context_at(0));
    assert!(!is_context_compaction(&moved, &compacted));
    assert!(!is_context_compaction(&compacted, &compacted));
}

#[test]
fn history_window_cut_cannot_reopen_an_interrupted_call_that_was_already_answered() {
    use trogonai_harness_types::history::InterruptedHistoryTurn;
    use trogonai_harness_types::persisted_result::{PersistedToolResult, PersistedToolStatus};
    use trogonai_harness_types::{ToolCallId, ToolName, chat::ToolCall};

    let call = ToolCall::local(
        ToolCallId::new("answered").expect("call"),
        ToolName::new("old_tool").expect("tool"),
        "{}".to_owned(),
    );
    let result = PersistedToolResult::new(
        call.id.clone(),
        call.name.clone(),
        PersistedToolStatus::Success,
        "old output",
    );
    let mut interrupted = InterruptedHistoryTurn::cancelled(UserTurn::new("input"));
    interrupted.completed_tool_names.push(call.name.clone());
    interrupted.tool_call = Some(call.clone());
    interrupted.assistant = Some("old preamble".into());
    interrupted
        .execution
        .tool_steps
        .push(ToolExecutionStep::new(vec![call], vec![result]));
    let history = [HistoryTurn::Interrupted(Box::new(interrupted))];
    let retained = context_history_range(
        &history,
        ContextHistoryCut {
            tool_steps: 1,
            ..Default::default()
        },
        None,
    )
    .expect("valid cut");
    let mut messages = vec![];
    crate::history_messages::append_history_messages(&mut messages, &retained);
    assert_eq!(messages.len(), 3);
    assert!(
        messages
            .iter()
            .all(|message| !message.content().unwrap_or_default().contains("old"))
    );
}

#[test]
fn history_window_repeated_compaction_accepts_only_an_unchanged_serialized_archive() {
    use crate::durable_turn::{durable_turn_json, parse_durable_turn};
    let mut previous = DurableHistory::new(vec![answered("input", "answer")]);
    previous
        .compact(CompactedSummaryHistoryTurn::new("first", 1, 1), None, None)
        .unwrap();
    previous.push(answered("next", "response"));
    let mut serialized = previous.clone();
    for turn in serialized.turns_mut() {
        *turn = parse_durable_turn(&durable_turn_json(turn)).expect("serialized turn");
    }
    serialized
        .compact(CompactedSummaryHistoryTurn::new("second", 2, 2), None, None)
        .unwrap();
    assert!(is_context_compaction(&previous, &serialized));
    if let HistoryTurn::CompactedSummary(first) = &mut serialized.turns_mut()[1] {
        first.summary = "altered".into();
    }
    assert!(!is_context_compaction(&previous, &serialized));
}
