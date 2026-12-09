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
