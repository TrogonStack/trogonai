//! A native session held open for writing, in either storage format.
//!
//! Starting a session still opens the event-log format; resuming one that
//! speaks the conversation format returns [`LoadedWritableSession`]. Callers
//! that may hold either variant go through this enum rather than picking one.

use trogonai_harness_types::history::{
    AssistantHistoryTurn, CompactedSummaryHistoryTurn, ContextHistoryCut, HistoryTurn,
};
use trogonai_harness_types::time::UnixMillis;

use crate::child_store::SessionChildCapability;
use crate::durable_state::DurableSessionState;
use crate::event_log::{Event, HistoryTurnCommitted, ReplacementReason};
use crate::loaded_writable::{LoadedWritableError, LoadedWritableSession, SessionUpdate};
use crate::log::{FailedTailDisposition, Options};
use crate::replay::CommitPosition;
use crate::resume_view::{Capture, WriteViewError};
use crate::writable::ChildCapabilityUnavailableError;
use crate::writable::commit::{CheckpointDemand, CommitError};
use crate::writable::{SessionHost, WritableSession};

/// A native session this run holds open for writing.
pub enum NativeWritableSession {
    /// An event-log session created or resumed before conversation migration.
    EventLog(WritableSession),
    /// A conversation-format session resumed or started in that format.
    Conversation(LoadedWritableSession),
}

impl std::fmt::Debug for NativeWritableSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EventLog(session) => session.fmt(formatter),
            Self::Conversation(session) => session.fmt(formatter),
        }
    }
}

impl NativeWritableSession {
    /// Wraps an event-log session.
    #[must_use]
    pub const fn from_event_log(session: WritableSession) -> Self {
        Self::EventLog(session)
    }

    /// Wraps a conversation-format session.
    #[must_use]
    pub const fn from_conversation(session: LoadedWritableSession) -> Self {
        Self::Conversation(session)
    }

    /// The session this run is speaking as.
    #[must_use]
    pub fn active_id(&self) -> &trogonai_harness_types::id::SessionId {
        match self {
            Self::EventLog(session) => session.active_id(),
            Self::Conversation(session) => session.active_id(),
        }
    }

    /// The session as it now stands.
    #[must_use]
    pub fn state(&self) -> &DurableSessionState {
        match self {
            Self::EventLog(session) => session.state(),
            Self::Conversation(session) => session.state(),
        }
    }

    /// The directory this session is written in.
    #[must_use]
    pub fn store(&self) -> &trogonai_harness_host::private_state::PrivateStore {
        match self {
            Self::EventLog(session) => session.store(),
            Self::Conversation(session) => session.store(),
        }
    }

    /// The session directory handle this run writes through.
    #[must_use]
    pub fn log(&self) -> &crate::log::WritableSessionDir {
        match self {
            Self::EventLog(session) => session.log(),
            Self::Conversation(session) => session.log(),
        }
    }

    /// Fails when this run no longer owns the session's writer, without
    /// writing. The event-log format can only tell that its writer was parked.
    pub async fn confirm_writer(&mut self) -> Result<(), LoadedWritableError> {
        match self {
            Self::EventLog(session) if session.log().is_parked() => Err(LoadedWritableError::WriterParked),
            Self::EventLog(_) => Ok(()),
            Self::Conversation(session) => session.confirm_writer().await,
        }
    }

    /// The session directory handle this run writes through, to be changed.
    pub fn log_mut(&mut self) -> &mut crate::log::WritableSessionDir {
        match self {
            Self::EventLog(session) => session.log_mut(),
            Self::Conversation(session) => session.log_mut(),
        }
    }

    /// The hold on what this session keeps beside its log.
    pub fn child_capability(&mut self) -> Result<&mut SessionChildCapability, ChildCapabilityUnavailableError> {
        match self {
            Self::EventLog(session) => session.child_capability(),
            Self::Conversation(session) => session.child_capability(),
        }
    }

    /// What this run knows about the prompt it is answering.
    #[must_use]
    pub fn external_prompt(&self) -> &crate::writable::ExternalPrompt {
        match self {
            Self::EventLog(session) => session.external_prompt(),
            Self::Conversation(session) => session.external_prompt(),
        }
    }

    /// What this run knows about the prompt it is answering, to be said.
    pub fn external_prompt_mut(&mut self) -> &mut crate::writable::ExternalPrompt {
        match self {
            Self::EventLog(session) => session.external_prompt_mut(),
            Self::Conversation(session) => session.external_prompt_mut(),
        }
    }

    /// The tail that reached the log and never became the committed boundary.
    #[must_use]
    pub fn degraded_tail(&self) -> Option<&crate::log::FailedTail> {
        match self {
            Self::EventLog(session) => session.degraded_tail(),
            Self::Conversation(_) => None,
        }
    }

    /// Whether nothing has happened in this session since it was started.
    #[must_use]
    pub fn is_pristine_started(&self) -> bool {
        match self {
            Self::EventLog(session) => session.is_pristine_started(),
            Self::Conversation(session) => session.is_pristine_started(),
        }
    }

    /// Whether the session has to be written down whole before it is closed.
    #[must_use]
    pub fn needs_final_state_replacement(&self) -> bool {
        match self {
            Self::EventLog(session) => session.needs_final_state_replacement(),
            Self::Conversation(session) => session.needs_final_state_replacement(),
        }
    }

    /// Whether the view a resume is offered from no longer matches the log.
    #[must_use]
    pub fn resume_view_stale(&self) -> bool {
        match self {
            Self::EventLog(session) => session.resume_view_stale(),
            Self::Conversation(session) => session.resume_view_stale(),
        }
    }

    /// Marks that the next complete frame should replace the cached view.
    pub fn mark_resume_view_stale(&mut self) {
        match self {
            Self::EventLog(session) => session.mark_resume_view_stale(),
            Self::Conversation(session) => session.mark_resume_view_stale(),
        }
    }

    /// Marks that the cached view now describes the current committed boundary.
    pub fn mark_resume_view_current(&mut self) {
        match self {
            Self::EventLog(session) => session.mark_resume_view_current(),
            Self::Conversation(session) => session.mark_resume_view_current(),
        }
    }

    /// Caches the screen a person is looking at beside the session.
    pub async fn write_resume_view(&self, capture: Capture, text: String) -> Result<(), WriteViewError> {
        match self {
            Self::EventLog(session) => session.write_resume_view(capture, text).await,
            Self::Conversation(_) => Ok(()),
        }
    }

    /// Files the turn's tool results beside the log, as the conversation log
    /// names every result by the artifact that holds it.
    pub async fn prepare_history_turn_for_commit(&mut self, turn: &mut HistoryTurn) -> Result<(), CommitError> {
        match self {
            Self::EventLog(_) => Ok(()),
            Self::Conversation(session) => session
                .prepare_history_turn_for_commit(turn)
                .await
                .map_err(map_loaded_commit_error),
        }
    }

    /// Appends one durable event and returns the new commit position.
    pub async fn append_event(
        &mut self,
        event: Event,
        timestamp: UnixMillis,
        failed_tail: FailedTailDisposition,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<CommitPosition, CommitError> {
        match self {
            Self::EventLog(session) => session.append_event(event, timestamp, failed_tail, options, host).await,
            Self::Conversation(session) => {
                let update = event_to_session_update(event)?;
                session
                    .append_event(update, timestamp.as_millis(), host.tracer)
                    .await
                    .map_err(map_loaded_commit_error)
            }
        }
    }

    /// Writes the whole session down again and makes that the boundary.
    pub async fn commit_state_replacement(
        &mut self,
        state: DurableSessionState,
        reason: ReplacementReason,
        failed_tail: FailedTailDisposition,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<CommitPosition, CommitError> {
        let _ = (reason, failed_tail);
        match self {
            Self::EventLog(session) => {
                session
                    .commit_state_replacement(state, reason, failed_tail, options, host)
                    .await
            }
            Self::Conversation(session) => {
                let timestamp_ms = UnixMillis::from_system_time(host.clock.now())
                    .ok_or(CommitError::ProjectionsUnwritable)?
                    .as_millis();
                session
                    .commit_durable_state_replacement(state, timestamp_ms)
                    .await
                    .map_err(map_loaded_commit_error)?;
                Ok(session.position())
            }
        }
    }

    /// Writes a kept tail down again, and the session it was meant to leave.
    pub async fn retry_degraded_with_state_replacement(
        &mut self,
        current_state: DurableSessionState,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        match self {
            Self::EventLog(session) => {
                session
                    .retry_degraded_with_state_replacement(current_state, options, host)
                    .await
            }
            Self::Conversation(_) => Ok(()),
        }
    }

    /// Confirms the session still stands where this run believes it does.
    pub async fn validate_resume_boundary(
        &mut self,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        match self {
            Self::EventLog(session) => session.validate_resume_boundary(options, host).await,
            Self::Conversation(_) => Ok(()),
        }
    }

    /// Brings the index and the latest pointer up to the session, when
    /// bookkeeping commits left them behind.
    pub async fn publish_listing_if_behind(&mut self, options: &Options, host: &SessionHost<'_>) {
        if let Self::EventLog(session) = self {
            session.publish_listing_if_behind(options, host).await;
        }
    }

    /// Writes what a reader may start from, when the log has grown enough.
    pub async fn write_checkpoint_if_due(
        &mut self,
        demand: CheckpointDemand,
        options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        match self {
            Self::EventLog(session) => session.write_checkpoint_if_due(demand, options, host).await,
            Self::Conversation(_) => Ok(()),
        }
    }

    /// Commits a context compaction checkpoint to the log.
    ///
    /// Conversation-format sessions write the checkpoint frame and any retained
    /// prefix turn. Event-log sessions accept only a bare summary turn; an
    /// active prefix or context cut requires the conversation format.
    pub async fn commit_context_compaction(
        &mut self,
        summary: CompactedSummaryHistoryTurn,
        active_prefix: Option<AssistantHistoryTurn>,
        retained_from: Option<ContextHistoryCut>,
        host: &SessionHost<'_>,
    ) -> Result<CommitPosition, CommitError> {
        if summary.summary.trim().is_empty() {
            return Err(CommitError::EmptyCompactionSummary);
        }
        let timestamp_ms = UnixMillis::from_system_time(host.clock.now())
            .ok_or(CommitError::ProjectionsUnwritable)?
            .as_millis();
        match self {
            Self::Conversation(session) => session
                .commit_context_compaction(summary, active_prefix, retained_from, timestamp_ms, host.tracer)
                .await
                .map_err(map_loaded_commit_error),
            Self::EventLog(session) => {
                if active_prefix.is_some() || retained_from.is_some() {
                    return Err(CommitError::ProjectionsUnwritable);
                }
                session
                    .append_event(
                        Event::HistoryTurnCommitted(HistoryTurnCommitted {
                            conversation_language: session.state().conversation_language.clone(),
                            total_input_tokens: session.state().total_input_tokens,
                            total_output_tokens: session.state().total_output_tokens,
                            work_id: None,
                            turn: HistoryTurn::CompactedSummary(summary),
                        }),
                        UnixMillis::new(timestamp_ms),
                        FailedTailDisposition::RollbackBeforeAdapterContinue,
                        &Options::default(),
                        host,
                    )
                    .await
            }
        }
    }

    /// Unwraps the conversation session, when the caller knows it has one.
    #[must_use]
    pub fn into_conversation(self) -> Option<LoadedWritableSession> {
        match self {
            Self::EventLog(_) => None,
            Self::Conversation(session) => Some(session),
        }
    }
}

fn event_to_session_update(event: Event) -> Result<SessionUpdate, CommitError> {
    match event {
        Event::HistoryTurnCommitted(payload) => Ok(SessionUpdate::HistoryTurnCommitted(payload)),
        Event::ReplyUsageRecorded(payload) => Ok(SessionUpdate::ReplyUsageRecorded(payload)),
        Event::TaskContractRecorded(payload) => Ok(SessionUpdate::TaskContractRecorded(payload)),
        Event::PreferencesChanged(payload) => Ok(SessionUpdate::PreferencesChanged(payload)),
        Event::WorkspaceRebound(payload) => Ok(SessionUpdate::WorkspaceRebound(payload)),
        Event::RecoveryCheckpointSet(payload) => Ok(SessionUpdate::RecoveryCheckpointSet(*payload)),
        Event::RecoveryCheckpointCleared => Ok(SessionUpdate::RecoveryCheckpointCleared),
        _ => Err(CommitError::Format(crate::event_log::EventLogError::InvalidFrame)),
    }
}

fn map_loaded_commit_error(error: LoadedWritableError) -> CommitError {
    match error {
        LoadedWritableError::Durable(error) => CommitError::Unavailable(error),
        LoadedWritableError::ImmutableSessionIdentity => {
            CommitError::Format(crate::event_log::EventLogError::ImmutableSessionIdentity)
        }
        LoadedWritableError::Writer(_)
        | LoadedWritableError::WriterParked
        | LoadedWritableError::ChildCapability(_)
        | LoadedWritableError::Metadata(_)
        | LoadedWritableError::Storage(_)
        | LoadedWritableError::Externalize(_) => CommitError::ProjectionsUnwritable,
    }
}

#[cfg(test)]
#[path = "native_writable_tests.rs"]
mod tests;
