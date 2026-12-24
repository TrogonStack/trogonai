//! Unit tests for the `ask::context_compaction` module.

use super::*;
use trogonai_harness_session::runtime::SessionRuntime;

#[test]
fn compaction_replaces_the_older_prefix_with_one_summary_turn() {
    let mut runtime = SessionRuntime::new(32);
    runtime.append_assistant_history_turn("first", "one");
    runtime.append_assistant_history_turn("second", "two");

    let prepared = prepare_compacted_history(
        runtime.history(),
        CompactedSummaryHistoryTurn::new("earlier", 1, 1),
        ContextHistoryCut {
            turns: 1,
            tool_steps: 0,
            steering: 0,
            external_observations: 0,
        },
    );

    assert_eq!(2, prepared.len());
    assert!(matches!(prepared[0], HistoryTurn::CompactedSummary(_)));
    let HistoryTurn::Assistant(turn) = &prepared[1] else {
        panic!("the recent turn is kept verbatim");
    };
    assert_eq!("second", turn.user.text);
    assert_eq!("two", turn.assistant);
}
