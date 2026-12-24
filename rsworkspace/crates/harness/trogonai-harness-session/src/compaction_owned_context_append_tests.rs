use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;

use super::*;

fn turn(text: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(text), "sure")))
}

#[test]
fn a_turn_that_fits_is_simply_added() {
    let mut context = vec![turn("one")];
    append_history_turn_to_owned_context(&mut context, turn("two"), 8);
    assert_eq!(context.len(), 2);
}

#[test]
fn a_turn_that_does_not_fit_puts_the_cap_back_on() {
    let mut context: Vec<HistoryTurn> = (0..8).map(|index| turn(&format!("turn {index}"))).collect();
    append_history_turn_to_owned_context(&mut context, turn("newest"), 4);

    assert_eq!(context.len(), 4);
    assert!(matches!(context[0], HistoryTurn::CompactedSummary(_)));
    assert_eq!(context[3].user().map(|user| user.text.as_str()), Some("newest"));
}
