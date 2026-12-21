//! A native session held open for writing.
//!
//! Wraps a conversation-format [`LoadedWritableSession`], taking the [`Event`]s
//! and answering with the [`CommitError`]s the prompt loops are written in. An
//! event-log session an older runtime left is imported into the conversation
//! format before it gets here.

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
use crate::writable::commit::CommitError;
use crate::writable::{ChildCapabilityUnavailableError, SessionHost};

/// A native session this run holds open for writing.
#[derive(Debug)]
pub struct NativeWritableSession(LoadedWritableSession);

impl NativeWritableSession {
    /// Wraps a conversation-format session.
    #[must_use]
    pub const fn from_conversation(session: LoadedWritableSession) -> Self {
        Self(session)
    }

    /// The conversation-format session underneath, to be changed.
    pub const fn conversation_mut(&mut self) -> &mut LoadedWritableSession {
        &mut self.0
    }

    /// Unwraps the conversation-format session.
    #[must_use]
    pub fn into_conversation(self) -> LoadedWritableSession {
        self.0
    }

    /// The session this run is speaking as.
    #[must_use]
    pub fn active_id(&self) -> &trogonai_harness_types::id::SessionId {
        self.0.active_id()
    }

    /// The session as it now stands.
    #[must_use]
    pub fn state(&self) -> &DurableSessionState {
        self.0.state()
    }

    /// The directory this session is written in.
    #[must_use]
    pub fn store(&self) -> &trogonai_harness_host::private_state::PrivateStore {
        self.0.store()
    }

    /// The session directory handle this run writes through.
    #[must_use]
    pub fn log(&self) -> &crate::log::WritableSessionDir {
        self.0.log()
    }

    /// Fails when this run no longer owns the session's writer, without
    /// writing.
    pub async fn confirm_writer(&mut self) -> Result<(), LoadedWritableError> {
        self.0.confirm_writer().await
    }

    /// The session directory handle this run writes through, to be changed.
    pub fn log_mut(&mut self) -> &mut crate::log::WritableSessionDir {
        self.0.log_mut()
    }

    /// The hold on what this session keeps beside its log.
    pub fn child_capability(&mut self) -> Result<&mut SessionChildCapability, ChildCapabilityUnavailableError> {
        self.0.child_capability()
    }

    /// What this run knows about the prompt it is answering.
    #[must_use]
    pub fn external_prompt(&self) -> &crate::writable::ExternalPrompt {
        self.0.external_prompt()
    }

    /// What this run knows about the prompt it is answering, to be said.
    pub fn external_prompt_mut(&mut self) -> &mut crate::writable::ExternalPrompt {
        self.0.external_prompt_mut()
    }

    /// Whether nothing has happened in this session since it was started.
    #[must_use]
    pub fn is_pristine_started(&self) -> bool {
        self.0.is_pristine_started()
    }

    /// Whether the view a resume is offered from no longer matches the log.
    #[must_use]
    pub fn resume_view_stale(&self) -> bool {
        self.0.resume_view_stale()
    }

    /// Marks that the next complete frame should replace the cached view.
    pub fn mark_resume_view_stale(&mut self) {
        self.0.mark_resume_view_stale();
    }

    /// Marks that the cached view now describes the current committed boundary.
    pub fn mark_resume_view_current(&mut self) {
        self.0.mark_resume_view_current();
    }

    /// Caches the screen a person is looking at beside the session.
    pub async fn write_resume_view(&self, capture: Capture, text: String) -> Result<(), WriteViewError> {
        self.0.write_resume_view(capture, text).await
    }

    /// Files the turn's tool results beside the log, as the conversation log
    /// names every result by the artifact that holds it.
    pub async fn prepare_history_turn_for_commit(&mut self, turn: &mut HistoryTurn) -> Result<(), CommitError> {
        self.0
            .prepare_history_turn_for_commit(turn)
            .await
            .map_err(map_loaded_commit_error)
    }

    /// Holds a turn the caller kept live after this session definitely refused
    /// to save it, so the next commit or close writes it again, in order.
    ///
    /// The caller must not retain a turn after an uncertain refusal
    /// ([`CommitError::Indeterminate`]): the log may already name it.
    pub fn retain_refused_history_turn(&mut self, payload: HistoryTurnCommitted, timestamp: UnixMillis) {
        self.0.retain_refused_history_turn(payload, timestamp.as_millis());
    }

    /// Whether turns this session refused are still owed to the log.
    #[must_use]
    pub fn has_refused_history_turns(&self) -> bool {
        self.0.has_refused_history_turns()
    }

    /// Writes the turns this session refused, in order, so they land before anything else.
    ///
    /// # Errors
    ///
    /// Returns the refusal that stopped the tail; the turns it did not reach stay owed.
    pub async fn flush_refused_history_turns(
        &mut self,
        _options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<(), CommitError> {
        self.0
            .flush_refused_history_turns(host.tracer)
            .await
            .map_err(map_loaded_commit_error)
    }

    /// Appends one durable event and returns the new commit position.
    pub async fn append_event(
        &mut self,
        event: Event,
        timestamp: UnixMillis,
        _failed_tail: FailedTailDisposition,
        _options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<CommitPosition, CommitError> {
        let update = event_to_session_update(event)?;
        self.0
            .append_event(update, timestamp.as_millis(), host.tracer)
            .await
            .map_err(map_loaded_commit_error)
    }

    /// Writes the whole session down again and makes that the boundary.
    pub async fn commit_state_replacement(
        &mut self,
        state: DurableSessionState,
        _reason: ReplacementReason,
        _failed_tail: FailedTailDisposition,
        _options: &Options,
        host: &SessionHost<'_>,
    ) -> Result<CommitPosition, CommitError> {
        let timestamp_ms = UnixMillis::from_system_time(host.clock.now())
            .ok_or(CommitError::ProjectionsUnwritable)?
            .as_millis();
        self.0
            .commit_durable_state_replacement(state, timestamp_ms)
            .await
            .map_err(map_loaded_commit_error)?;
        Ok(self.0.position())
    }

    /// Commits a context compaction checkpoint, and any retained prefix turn,
    /// to the log.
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
        self.0
            .commit_context_compaction(summary, active_prefix, retained_from, timestamp_ms, host.tracer)
            .await
            .map_err(map_loaded_commit_error)
    }
}

fn event_to_session_update(event: Event) -> Result<SessionUpdate, CommitError> {
    match event {
        Event::HistoryTurnCommitted(payload) => Ok(SessionUpdate::HistoryTurnCommitted(payload)),
        Event::ReplyUsageRecorded(payload) => Ok(SessionUpdate::ReplyUsageRecorded(payload)),
        Event::TaskContractRecorded(payload) => Ok(SessionUpdate::TaskContractRecorded(payload)),
        Event::TranscriptAdopted(payload) => Ok(SessionUpdate::TranscriptAdopted(payload)),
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
        LoadedWritableError::Writer(
            crate::conversation_writer::ConversationWriterError::SessionPersistenceUncertain,
        ) => CommitError::Indeterminate,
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
