use super::*;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_agent::portable_journal::{Journal, JournalEvent};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_host::memory::MemoryJournalStore;
use trogonai_harness_session::WorkspaceRoot;
use trogonai_harness_session::durable_state::DurableSessionPreferences;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::{ModelId, SessionId, UnixMillis, UserTurn};

fn turn(prompt: &str) -> HistoryTurn {
    answered(prompt, "reply")
}

fn answered(prompt: &str, reply: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(prompt), reply)))
}

fn journal_of(turns: &[&str]) -> JournalState {
    let store = Arc::new(MemoryJournalStore::default());
    let mut journal =
        block_on(Journal::open(store, JournalId::new("session-a").expect("a journal id"))).expect("it opens");
    for prompt in turns {
        block_on(journal.append(JournalEvent::TurnCommitted(turn(prompt)))).expect("the turn commits");
    }
    journal.state().clone()
}

fn local_of(turns: &[&str]) -> DurableSessionState {
    let mut state = DurableSessionState::new(
        SessionId::new("session-a").expect("a session id"),
        WorkspaceRoot::new("/work/project").expect("a workspace root"),
        UnixMillis::new(1),
        DurableSessionPreferences::new(ModelId::new("gpt-4").expect("a model id")),
    );
    state.history = DurableHistory::new(turns.iter().map(|prompt| turn(prompt)).collect());
    state
}

#[test]
fn a_local_record_with_every_journaled_turn_is_current() {
    assert_eq!(
        standing(&journal_of(&["one", "two"]), &local_of(&["one", "two"])),
        Ok(Standing::Current)
    );
}

#[test]
fn a_local_record_missing_the_last_journaled_turn_is_behind() {
    assert_eq!(
        standing(&journal_of(&["one", "two"]), &local_of(&["one"])),
        Ok(Standing::LocalBehind)
    );
}

#[test]
fn a_local_turn_the_journal_does_not_have_fails_closed() {
    assert_eq!(
        standing(&journal_of(&["one"]), &local_of(&["one", "two"])),
        Err(JournalError::Invalid)
    );
}

#[test]
fn a_local_turn_that_differs_from_the_journals_fails_closed() {
    assert_eq!(
        standing(&journal_of(&["one", "two"]), &local_of(&["one", "other"])),
        Err(JournalError::Invalid)
    );
}

#[test]
fn the_same_prompt_with_a_different_answer_is_a_different_turn() {
    let mut local = local_of(&[]);
    local.history = DurableHistory::new(vec![answered("continue", "something else")]);
    assert_eq!(standing(&journal_of(&["continue"]), &local), Err(JournalError::Invalid));
}

#[test]
fn an_empty_journal_beside_local_turns_means_the_session_was_never_journaled() {
    assert_eq!(
        standing(&journal_of(&[]), &local_of(&["one"])),
        Ok(Standing::NeverJournaled)
    );
}

#[test]
fn an_empty_journal_beside_an_empty_session_is_current() {
    assert_eq!(standing(&journal_of(&[]), &local_of(&[])), Ok(Standing::Current));
}

#[test]
fn the_record_written_back_carries_the_journals_turns() {
    let record = record_from_journal(local_of(&["one"]), &journal_of(&["one", "two"])).expect("a record");
    assert_eq!(record.history.turns(), &[turn("one"), turn("two")]);
    assert_eq!(standing(&journal_of(&["one", "two"]), &record), Ok(Standing::Current));
}
