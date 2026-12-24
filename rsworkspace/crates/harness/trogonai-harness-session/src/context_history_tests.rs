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
