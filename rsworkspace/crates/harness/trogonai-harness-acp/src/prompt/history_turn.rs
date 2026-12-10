//! Ending a turn, and writing down what it left behind.
//!
//! [committer]: crate::active_session::ActiveSessionState::history_turn_committer

use std::sync::atomic::Ordering;

use thiserror::Error;
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_session::event_log::{Event, EventLogError, HistoryTurnCommitted};
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_subagent::resume_admission::retain_external_root_user_turn;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::{
    Disposition, MessageId, ModelRecoveryCause, TurnId, TurnOperation, TurnPresentationOutcome, UnixMillis, UserTurn,
};

use crate::active_session::ActiveSessionState;
use crate::prompt_lifecycle::give_up;
use crate::prompt_seam::TerminalOutcome;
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
        self.note_ending(outcome, disposition);
        let cancel_requested = self.handles().session.cancel_flag.load(Ordering::SeqCst);
        self.finish_open_tool_calls(unfinished_tool_call_text(outcome, cancel_requested));
    }

    /// Chooses what the client will be told stopped the turn.
    pub fn note_ending(&mut self, outcome: TurnPresentationOutcome, disposition: Option<Disposition>) {
        if matches!(disposition, Some(Disposition::LengthLimited)) {
            self.set_stop_reason(StopReason::MaxOutputTokens);
        } else if matches!(
            outcome,
            TurnPresentationOutcome::Failed | TurnPresentationOutcome::Paused
        ) {
            self.set_stop_reason(StopReason::Refused);
        }
    }

    /// How the client is told the turn ended, as it stands now.
    pub(super) fn ending(&self) -> TerminalOutcome {
        let session = &self.handles().session;
        let cancelled = session.cancel_flag.load(Ordering::SeqCst);
        // A turn the provider could not serve is answered as an error:
        // `refusal` is the model declining, which a client must not retry.
        if let Some(failure) = self.provider_failure().filter(|_| !cancelled) {
            return TerminalOutcome::RpcError(crate::jsonrpc::RpcError::provider_failure(failure));
        }
        let reason = if cancelled {
            StopReason::Cancelled
        } else {
            self.stop_reason()
        };
        TerminalOutcome::ended(reason, *session.kernel_turn_usage.borrow())
    }

    /// Writes what the client was told about its prompt beside what it said,
    /// so a fresh process names the message and answers a retry the same way.
    ///
    /// Only the root turn is that prompt: a child's turn shares the root's
    /// lifecycle. The journal keeps its own account of its inputs.
    pub(super) fn keep_prompt_identity(&self, user: &mut UserTurn, ended: Option<&TerminalOutcome>) {
        let handles = self.handles();
        if self.delegating_call().is_some() {
            return;
        }
        if let Some(message_id) = handles
            .lifecycle
            .accepted_message_id()
            .and_then(|id| MessageId::new(id).ok())
        {
            user.message_id = Some(message_id);
        }
        self.keep_operations(&mut user.operations, ended);
    }

    /// Adds the prompt's operation to the ones its turn answers.
    pub(super) fn keep_operations(&self, operations: &mut Vec<TurnOperation>, ended: Option<&TerminalOutcome>) {
        let handles = self.handles();
        if self.delegating_call().is_none() && !handles.session.journal.is_attached() {
            let version = handles.connection.borrow().protocol_version;
            handles.lifecycle.keep_operations(operations, version, ended);
        }
    }

    /// Offers a finished turn to the session's durable history.
    ///
    /// # Errors
    ///
    /// See [`HistoryTurnError`].
    pub async fn propagate_history_turn(&self, mut turn: HistoryTurn) -> Result<(), HistoryTurnError> {
        let handles = self.handles();
        if let Some(user) = turn.user_mut() {
            self.keep_prompt_identity(user, Some(&self.ending()));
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

/// Moves a turn that was cut off into the history, for a prompt that does not
/// continue it: what was asked, and any call that was running, stay there.
///
/// A compaction cut off before it was committed left no turn to keep.
pub(crate) async fn give_up_kept_turn(
    active: &ActiveSessionState,
    mut checkpoint: RecoveryCheckpoint,
    host: &ServerHost,
) -> Result<(), HistoryTurnError> {
    if checkpoint.cause == ModelRecoveryCause::CompactionPrepared {
        return Ok(());
    }
    give_up(&mut checkpoint.user.operations);
    persist_acp_history_turn(active, checkpoint.superseded_turn(), &host.log_options, host, None).await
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
    if let Some(user) = turn.user() {
        active.settle_operations(user).await;
    }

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
