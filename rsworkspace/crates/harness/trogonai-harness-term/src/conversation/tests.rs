use std::time::Duration;

use super::*;

#[test]
fn a_finished_turn_keeps_its_summary_in_history() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("hello"), "hi")));
    let summary = TurnSummary {
        duration: Duration::from_secs(2),
        ..TurnSummary::default()
    };
    let mut finished = FinishedPrompt::new(turn);
    finished.summary = Some(summary);

    let (kept, shown) = summarized(&finished);

    assert_eq!(shown, Some(summary));
    assert_eq!(kept.turn.summary(), Some(summary));
}

#[test]
fn an_unmeasured_turn_shows_no_summary() {
    let turn = HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new("hello"), "hi")));
    let (kept, shown) = summarized(&FinishedPrompt::new(turn));
    assert_eq!(shown, None);
    assert_eq!(kept.turn.summary(), None);
}
