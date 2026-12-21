use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;

use super::*;

fn turn(text: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(text), "sure")))
}

fn summary(text: &str) -> HistoryTurn {
    HistoryTurn::CompactedSummary(CompactedSummaryHistoryTurn::new(text, 3, 1))
}

fn texts(history: &[HistoryTurn]) -> Vec<String> {
    history
        .iter()
        .map(|entry| match entry {
            HistoryTurn::CompactedSummary(entry) => format!("summary:{}", entry.summary),
            other => other.user().map_or_else(String::new, |user| user.text.clone()),
        })
        .collect()
}

#[test]
fn a_conversation_nothing_has_forgotten_is_copied_as_it_stands() {
    let history = vec![turn("one"), turn("two")];
    let snapshot = snapshot_owned_context_history(&history, 0, 0);
    assert_eq!(texts(&snapshot), vec!["one".to_owned(), "two".to_owned()]);
}

#[test]
fn what_the_conversation_has_forgotten_arrives_as_one_summary() {
    let history = vec![turn("one"), turn("two"), turn("three")];
    let snapshot = snapshot_owned_context_history(&history, 2, 0);

    assert_eq!(snapshot.len(), 2);
    assert!(matches!(snapshot[0], HistoryTurn::CompactedSummary(_)));
    assert_eq!(texts(&snapshot)[1], "three");
}

#[test]
fn a_prefix_that_is_only_an_earlier_summary_is_carried_across() {
    let history = vec![summary("older turns"), turn("one")];
    let snapshot = snapshot_owned_context_history(&history, 1, 0);
    assert_eq!(
        texts(&snapshot),
        vec!["summary:older turns".to_owned(), "one".to_owned()]
    );
}

#[test]
fn a_start_past_the_end_of_the_conversation_summarizes_all_of_it() {
    let history = vec![turn("one"), turn("two")];
    let snapshot = snapshot_owned_context_history(&history, 99, 0);

    assert_eq!(snapshot.len(), 1);
    assert!(matches!(snapshot[0], HistoryTurn::CompactedSummary(_)));
}

#[test]
fn the_snapshot_is_capped_the_way_a_live_conversation_is() {
    let history: Vec<HistoryTurn> = (0..10).map(|index| turn(&format!("turn {index}"))).collect();
    let snapshot = snapshot_owned_context_history(&history, 0, 3);

    assert_eq!(snapshot.len(), 3);
    assert!(matches!(snapshot[0], HistoryTurn::CompactedSummary(_)));
    assert_eq!(texts(&snapshot)[2], "turn 9");
}
