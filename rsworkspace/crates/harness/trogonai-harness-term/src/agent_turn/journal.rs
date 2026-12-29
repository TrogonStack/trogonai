//! The terminal session writer stays canonical. A journal grant adds a
//! second durable record and requires agreement before another turn starts.

use std::rc::Rc;

use trogonai_harness_agent::portable_journal::{Journal, JournalEvent, JournalState};
use trogonai_harness_types::HistoryTurn;

use crate::Runtime;

pub(super) async fn run(runtime: Rc<Runtime>, execute: impl Future<Output = Result<(), String>>) -> Result<(), String> {
    if !runtime.journal_granted {
        return execute.await;
    }
    let (session, history) = {
        let state = runtime.session_state.borrow();
        let session = state
            .persistence
            .active_session_id()
            .cloned()
            .ok_or("no active journal session")?;
        (session, state.session.shared_history())
    };
    let mut journal = trogonai_harness_guest_backend::terminal_backend::open_journal(&session).await?;
    prepare(&mut journal, &history).await?;
    drop(history);
    let result = execute.await;
    let history = {
        let state = runtime.session_state.borrow();
        if state.persistence.active_session_id() != Some(&session) {
            return Err("journal session changed during the turn".into());
        }
        state.session.shared_history()
    };
    record(&mut journal, &history).await?;
    result
}

async fn prepare(journal: &mut Journal, history: &[HistoryTurn]) -> Result<(), String> {
    if journal.state().open_turn().is_some() || journal.state().pending_inputs().next().is_some() {
        return Err("journal contains unfinished work requiring recovery".into());
    }
    if !history.is_empty() && journal.state() == &JournalState::default() {
        journal
            .append(JournalEvent::HistoryReplaced(history.to_vec()))
            .await
            .map_err(|error| error.to_string())?;
    }
    // The session save can succeed just before a journal append fails.
    if history.len() > journal.state().history().len()
        && let Some(missing) = history.strip_prefix(journal.state().history())
    {
        for turn in missing {
            journal
                .append(JournalEvent::TurnCommitted(turn.clone()))
                .await
                .map_err(|error| error.to_string())?;
        }
        journal.snapshot().await.map_err(|error| error.to_string())?;
    }
    if journal.state().history() != history {
        return Err("journal and terminal session history disagree".into());
    }
    Ok(())
}

async fn record(journal: &mut Journal, history: &[HistoryTurn]) -> Result<(), String> {
    match history.strip_prefix(journal.state().history()) {
        Some([]) => Ok(()),
        Some([turn]) => {
            journal
                .append(JournalEvent::TurnCommitted(turn.clone()))
                .await
                .map_err(|error| error.to_string())?;
            journal.snapshot().await.map_err(|error| error.to_string())
        }
        _ => Err("terminal session history changed outside the active turn".into()),
    }
}

#[cfg(test)]
mod tests;
