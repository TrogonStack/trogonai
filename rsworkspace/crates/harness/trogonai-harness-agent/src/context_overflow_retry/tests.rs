use std::num::NonZeroU32;

use trogonai_harness_session::history_messages::append_history_messages_budgeted;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;

use super::*;

fn turn(index: usize) -> HistoryTurn {
    let text = format!("{} {index}", "word ".repeat(40));
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(text.clone()), text)))
}

fn history(turns: usize) -> Vec<HistoryTurn> {
    (0..turns).map(turn).collect()
}

fn capabilities(context_window: u32) -> Capabilities {
    Capabilities::for_model("rust/fixture1").with_context_window(NonZeroU32::new(context_window))
}

#[test]
fn a_turn_that_would_be_refused_sheds_before_it_ever_asks() {
    let caps = capabilities(2_000);
    let opened = history(20);
    let full = {
        let mut messages = Vec::new();
        append_history_messages_budgeted(&mut messages, &opened, HistoryBudget::of_tokens(usize::MAX));
        messages
    };
    let mut retry = ContextOverflowRetry::keeping(None);

    assert!(retry.shed_for_budget(&opened, &caps));
    assert!(
        retry.durable_history(&full).len() < full.len(),
        "the shed history is smaller than what the turn opened on"
    );
}

#[test]
fn the_one_retry_a_turn_spends_is_spent_whichever_gate_spends_it() {
    let caps = capabilities(2_000);
    let opened = history(20);
    let mut retry = ContextOverflowRetry::keeping(None);

    assert!(retry.shed_for_budget(&opened, &caps));
    assert!(
        !retry.shed_for_budget(&opened, &caps),
        "a turn gets one overflow retry, not one per gate"
    );
}

#[test]
fn a_single_turn_has_nothing_older_to_shed() {
    let caps = capabilities(1_000_000);
    let opened = history(1);
    let mut retry = ContextOverflowRetry::keeping(None);

    assert!(!retry.shed_for_budget(&opened, &caps));
    assert!(retry.durable_history(&[Message::user("kept")]).len() == 1);
}

#[test]
fn a_shed_that_drops_the_turn_carrying_the_kept_note_puts_it_back_once() {
    let caps = capabilities(2_000);
    let note = trogonai_harness_types::context_note::ContextNote {
        kind: trogonai_harness_types::context_note::ContextNoteKind::RuntimeGuidance,
        sources: Vec::new(),
        text: "2 earlier sessions in this project".to_owned(),
    };
    let listing = Message::ContextNote { note: note.clone() };
    let mut opened = history(20);
    let HistoryTurn::Assistant(first) = &mut opened[0] else {
        unreachable!("the fixture answers every turn");
    };
    first
        .execution
        .context_notes
        .push(trogonai_harness_types::context_note::PersistedContextNote {
            note,
            after_tool_steps: 0,
        });
    let mut retry = ContextOverflowRetry::keeping(Some(listing.clone()));

    assert!(retry.shed_for_budget(&opened, &caps));
    let shed = retry.durable_history(&[]);
    assert_eq!(
        shed.iter().filter(|message| **message == listing).count(),
        1,
        "{shed:?}"
    );
}

#[test]
fn a_turn_keeping_its_whole_history_never_sheds_it_and_keeps_its_retry() {
    let caps = capabilities(2_000);
    let opened = history(20);
    let full = [Message::user("everything the turn opened on")];
    let too_long = ProviderError::BadRequest("prompt is too long: 9000 tokens > 2000 maximum".to_owned());
    let facts = OverflowFacts {
        history: &opened,
        capabilities: &caps,
        replay_safe: true,
        cancelled: false,
    };
    let mut whole = ContextOverflowRetry::keeping(None).under(HistoryStrategy::Whole);

    assert!(!whole.shed_for_budget(&opened, &caps), "no shed before asking");
    assert!(!whole.shed_for(&too_long, facts), "no shed after a refusal");
    assert_eq!(whole.state, ContextOverflowRecoveryState::Ready);
    assert_eq!(whole.durable_history(&full), full.as_slice());

    let mut shedding = ContextOverflowRetry::keeping(None);
    assert!(
        shedding.shed_for(&too_long, facts),
        "the same refusal sheds under the default strategy"
    );
}

#[test]
fn a_turn_reserving_tokens_sheds_older_history_down_from_what_it_reserves() {
    let caps = capabilities(4_000);
    let opened = history(40);
    let mut reserving = ContextOverflowRetry::keeping(None).under(HistoryStrategy::ReserveTokens(1_000));
    let mut shedding = ContextOverflowRetry::keeping(None);

    assert!(reserving.shed_for_budget(&opened, &caps));
    assert!(shedding.shed_for_budget(&opened, &caps));
    assert!(
        reserving.durable_history(&[]).len() > shedding.durable_history(&[]).len(),
        "reserving 1000 of 4000 tokens keeps more than the default quarter of the window"
    );
}

#[test]
fn history_window_overflow_does_not_retry_an_identical_window_after_opening_trim() {
    let turns = [20, 20, 70].map(|cost| {
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("word ".repeat(cost)),
            "",
        )))
    });
    let ceiling = HistoryBudget::of_tokens(100);
    let mut opened = Vec::new();
    append_history_messages_budgeted(&mut opened, &turns, ceiling);
    assert_eq!(opened.len(), 2, "trim notice and only the newest turn");
    assert!(shed_older_history(&turns, ceiling).is_none());
}

#[test]
fn overflow_never_replays_a_cancelled_or_already_visible_call() {
    let history = history(3);
    let capabilities = capabilities(10_000);
    let refusal = ProviderError::BadRequest("prompt is too long: 11000 tokens > 10000 maximum".into());
    for (cancelled, replay_safe) in [(true, true), (false, false)] {
        let mut retry = ContextOverflowRetry::keeping(None);
        assert!(!retry.shed_for(
            &refusal,
            OverflowFacts {
                history: &history,
                capabilities: &capabilities,
                replay_safe,
                cancelled,
            }
        ));
        assert_eq!(retry.state, ContextOverflowRecoveryState::Ready);
    }
}

#[test]
fn history_window_stops_counting_at_the_first_turn_outside_the_budget() {
    let turns = [5, 150, 10, 20].map(|cost| {
        HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(
            UserTurn::new("word ".repeat(cost)),
            "",
        )))
    });
    let carried = CarriedHistory::within(&turns, HistoryBudget::of_tokens(100));
    assert_eq!((carried.turns, carried.tokens), (2, 30));
}
