//! How a loaded or resumed session's local record stands against its journal.
//!
//! A turn reaches the journal before the local record (see
//! `persist_acp_history_turn`), so the journal is the authority: a crash
//! between the two writes leaves the local record behind, never ahead. A
//! journaled session also keeps its open turn only in the journal.
//!
//! The rule for a session that has both:
//! - The journal holds no turns, no open turn and no pending input, but the
//!   local record holds turns: the session was started before journaling was
//!   configured. It loads from its local record and stays unjournaled.
//! - Every local turn matches the journal's turn at the same place: the
//!   journal wins. Turns the local record is missing, and a context start the
//!   journal moved, are written back to the local record.
//! - Anything else, a local turn the journal does not have or one that differs
//!   from the journal's, fails the load: neither record can be trusted to
//!   replace the other.

use trogonai_harness_agent::portable_journal::{JournalError, JournalState};
use trogonai_harness_session::durable_state::{DurableHistory, DurableSessionState};
use trogonai_harness_types::HistoryTurn;

/// How a session's local record stands against its journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Standing {
    /// The journal holds nothing while the local record holds turns.
    NeverJournaled,
    /// The local record holds everything the journal does.
    Current,
    /// The journal holds turns the local record is missing, or a context
    /// start further on.
    LocalBehind,
}

/// Whether `journal` holds nothing a session would be restored from.
pub(super) fn holds_no_session(journal: &JournalState) -> bool {
    journal.history().is_empty() && journal.open_turn().is_none() && journal.pending_inputs().next().is_none()
}

/// How `local` stands against `journal`.
///
/// # Errors
///
/// [`JournalError::Invalid`] when the two disagree: the local record holds a
/// turn the journal does not, or the same place holds different turns.
pub(super) fn standing(journal: &JournalState, local: &DurableSessionState) -> Result<Standing, JournalError> {
    let local_turns = local.history.turns();
    if holds_no_session(journal) {
        return Ok(if local_turns.is_empty() && local.recovery_checkpoint.is_none() {
            Standing::Current
        } else {
            Standing::NeverJournaled
        });
    }
    let journal_turns = journal.history();
    if local_turns.len() > journal_turns.len()
        || !local_turns
            .iter()
            .zip(journal_turns)
            .all(|(local, journaled)| same_turn(local, journaled))
    {
        return Err(JournalError::Invalid);
    }
    if local_turns.len() < journal_turns.len() || local.history.context_start() != journal.context_history_start() {
        return Ok(Standing::LocalBehind);
    }
    // A turn left open locally must be the one the journal holds open.
    if let Some(kept) = &local.recovery_checkpoint
        && journal
            .open_turn()
            .is_none_or(|open| open.checkpoint().user != kept.user)
    {
        return Err(JournalError::Invalid);
    }
    Ok(Standing::Current)
}

/// `record` with the journal's history, ready to replace the local record.
///
/// The open turn stays in the journal, so the local record keeps none.
pub(super) fn record_from_journal(
    mut record: DurableSessionState,
    journal: &JournalState,
) -> Option<DurableSessionState> {
    record.history = DurableHistory::restored(journal.history().to_vec(), journal.context_history_start())?;
    record.recovery_checkpoint = None;
    Some(record)
}

/// Whether two turns are the same turn, read from two records.
///
/// The local record files tool results beside the log and names them there,
/// so the two copies of one turn are not equal byte for byte, and
/// `JournalState::authenticates_history` cannot compare them. Everything but
/// the result bodies must match: what the user asked, what the model
/// answered, and which calls it made.
fn same_turn(local: &HistoryTurn, journaled: &HistoryTurn) -> bool {
    let calls = |turn: &HistoryTurn| -> Vec<_> {
        turn.execution()
            .into_iter()
            .flat_map(|execution| &execution.tool_steps)
            .flat_map(|step| &step.tool_calls)
            .map(|call| (call.id.clone(), call.name.clone()))
            .collect()
    };
    let same_text = match (local, journaled) {
        (HistoryTurn::CompactedSummary(local), HistoryTurn::CompactedSummary(journaled)) => {
            local.summary == journaled.summary
        }
        (HistoryTurn::Assistant(local), HistoryTurn::Assistant(journaled)) => {
            local.user.text == journaled.user.text && local.assistant == journaled.assistant
        }
        (HistoryTurn::Interrupted(local), HistoryTurn::Interrupted(journaled)) => {
            local.user.text == journaled.user.text && local.assistant == journaled.assistant
        }
        _ => false,
    };
    same_text && calls(local) == calls(journaled)
}

#[cfg(test)]
mod tests {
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
}
