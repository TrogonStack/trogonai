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
mod tests;
