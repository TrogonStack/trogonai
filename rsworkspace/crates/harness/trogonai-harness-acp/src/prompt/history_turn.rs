//! Ending a turn, and writing down what it left behind.
//!
//! [committer]: crate::active_session::ActiveSessionState::history_turn_committer

use std::sync::atomic::Ordering;

use thiserror::Error;
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::event_log::{Event, EventLogError, HistoryTurnCommitted};
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_subagent::resume_admission::retain_external_root_user_turn;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{Disposition, TurnId, TurnPresentationOutcome, UnixMillis};

use crate::active_session::ActiveSessionState;
use crate::server::ServerHost;
use crate::wire::StopReason;

use super::context::AcpContext;
use super::recovery_checkpoint::{
    RecoveryCheckpointError, append_steers, commit_acp_state_replacement, current_acp_state,
};

/// Why a turn's history could not be written down.
#[derive(Debug, Error)]
pub enum HistoryTurnError {
    /// The session has nowhere to write to: a wasm host, or a native session
    /// between opening its log and adopting a store.
    #[error("the session has no writable log")]
    Unavailable,
    /// The session's arm - a wasm session, in practice, the only arm this
    /// seam ever answers for - could not commit the turn through its
    /// [`crate::history_turn_committer::HistoryTurnCommitter`].
    #[error(transparent)]
    HistoryTurnCommit(#[from] crate::history_turn_committer::HistoryTurnCommitError),
    /// A portable durability barrier failed.
    #[error(transparent)]
    Journal(#[from] trogonai_harness_agent::portable_journal::JournalError),
    /// A recovery checkpoint could not be read or replaced.
    #[error(transparent)]
    RecoveryCheckpoint(#[from] RecoveryCheckpointError),
    /// The session directory refused or lost the write.
    #[error(transparent)]
    Commit(#[from] CommitError),
}

/// The text of the final update for a tool call a finished turn left open.
///
/// It matches the terminal transcript's wording for the same outcome, and a requested cancel
/// reads as one even when the turn ends as failed.
#[must_use]
pub fn unfinished_tool_call_text(outcome: TurnPresentationOutcome, cancel_requested: bool) -> &'static str {
    if cancel_requested {
        return "Cancelled";
    }
    match outcome {
        TurnPresentationOutcome::Completed => "Tool completion was not reported",
        TurnPresentationOutcome::Interrupted => "Cancelled",
        TurnPresentationOutcome::Failed => "Tool failed",
        TurnPresentationOutcome::Paused => "Tool state preserved for recovery",
    }
}

impl<Transport> AcpContext<Transport> {
    /// Ends a turn, choosing what the client will be told stopped it.
    ///
    /// `disposition` is
    /// [`trogonai_harness_types::Disposition`](trogonai_harness_types::completion::Disposition),
    /// the payload decoder's completion outcome - the one of this workspace's four
    /// `Disposition` types `trogonai_harness_agent::finalization::TurnClosing:: finalize_turn`
    /// actually names.
    pub fn finalize_turn(&mut self, turn: TurnId, outcome: TurnPresentationOutcome, disposition: Option<Disposition>) {
        debug_assert_ne!(
            turn.get(),
            0,
            "a turn is never finalized under the identity that means \"no turn\""
        );
        self.observe(trogonai_harness_output::session_event::SessionEvent::TurnFinished { outcome });
        if matches!(disposition, Some(Disposition::LengthLimited)) {
            self.set_stop_reason(StopReason::MaxOutputTokens);
        } else if matches!(
            outcome,
            TurnPresentationOutcome::Failed | TurnPresentationOutcome::Paused
        ) {
            self.set_stop_reason(StopReason::Refused);
        }
        let cancel_requested = self.handles().session.cancel_flag.load(Ordering::SeqCst);
        self.finish_open_tool_calls(unfinished_tool_call_text(outcome, cancel_requested));
    }

    /// Offers a finished turn to the session's durable history.
    ///
    /// # Errors
    ///
    /// See [`HistoryTurnError`].
    pub async fn propagate_history_turn(&self, mut turn: HistoryTurn) -> Result<(), HistoryTurnError> {
        let handles = self.handles();
        // A root turn keeps the id its message was accepted under, so a
        // resumed session replays the message under the id its client was
        // told. A child's turn shares the root's lifecycle but is not that
        // message, so it is left unnamed.
        if self.delegating_call().is_none()
            && let Some(user) = turn.user_mut()
            && let Some(message_id) = handles
                .lifecycle
                .accepted_message_id()
                .and_then(|id| trogonai_harness_types::MessageId::new(id).ok())
        {
            user.message_id = Some(message_id);
        }
        // A turn stopped before placing guidance it accepted keeps it: the
        // user said it, and the next turn's model is shown what they said. The
        // journal accounts for its own inputs.
        if self.delegating_call().is_none()
            && !handles.session.journal.is_attached()
            && let HistoryTurn::Interrupted(interrupted) = &mut turn
        {
            append_steers(&mut interrupted.execution, handles.session.steering.take_unplaced());
        }
        let hooks = handles
            .hooks
            .as_ref()
            .map(|hooks| (hooks, handles.session.session_id.clone(), self.turn_id()));
        persist_acp_history_turn(&handles.session, turn, &handles.host.log_options, &handles.host, hooks).await
    }
}

/// Writes one finished turn into the session's runtime history and, on a
/// native session, into its durable log.
pub(crate) async fn persist_acp_history_turn(
    active: &ActiveSessionState,
    turn: HistoryTurn,
    options: &Options,
    host: &ServerHost,
    hooks: Option<(
        &crate::hooks::HookPublisher,
        trogonai_harness_types::SessionId,
        trogonai_harness_types::TurnId,
    )>,
) -> Result<(), HistoryTurnError> {
    let settings = active.settings().clone();
    let steers = active.steering.snapshot();
    let committed = active.journal.commit(turn, &settings, &steers).await;
    if let Some((hooks, session_id, turn_id)) = hooks.filter(|_| active.journal.is_attached()) {
        let reason = committed.as_ref().err().map(ToString::to_string);
        hooks.journal_commit(&session_id, turn_id, reason.as_deref().map_or(Ok(()), Err));
    }
    let mut turn = committed?;
    active.runtime.borrow_mut().append_history_entry(turn.clone());
    active.publish_kernel_snapshot(None);

    let mut log = active.log.lock().await;
    let Some(writable) = log.as_mut() else {
        return if active.wasm.borrow().is_some() {
            active
                .history_turn_committer
                .commit_history_turn(active, host, &turn)
                .await
                .map_err(HistoryTurnError::from)
        } else if active.journal.is_attached() {
            Ok(())
        } else {
            Err(HistoryTurnError::Unavailable)
        };
    };
    active.persist_noted_tool_identities(writable).await;
    writable.prepare_history_turn_for_commit(&mut turn).await?;

    let session_host = host.session_host();
    if let NativeWritableSession::Conversation(session) = writable {
        retain_external_root_user_turn(session, &turn);
    }

    if writable.degraded_tail().is_some() {
        let now = UnixMillis::from_system_time(session_host.clock.now()).unwrap_or(UnixMillis::new(0));
        let mut current = current_acp_state(active, writable, now)?;
        current.recovery_checkpoint = None;
        writable
            .retry_degraded_with_state_replacement(current, options, &session_host)
            .await?;
        return Ok(());
    }

    let now = UnixMillis::from_system_time(session_host.clock.now()).unwrap_or(UnixMillis::new(0));
    let event = {
        let runtime = active.runtime.borrow();
        Event::HistoryTurnCommitted(HistoryTurnCommitted {
            conversation_language: runtime.conversation_language().clone(),
            total_input_tokens: writable.state().total_input_tokens,
            total_output_tokens: writable.state().total_output_tokens,
            work_id: None,
            turn: turn.clone(),
        })
    };
    match writable
        .append_event(
            event,
            now,
            FailedTailDisposition::RetryExpectedTail,
            options,
            &session_host,
        )
        .await
    {
        Ok(_) => Ok(()),
        Err(CommitError::Format(EventLogError::FrameTooLarge)) => {
            commit_acp_state_replacement(active, writable, true, options, &session_host).await?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

#[cfg(test)]
mod tests;
