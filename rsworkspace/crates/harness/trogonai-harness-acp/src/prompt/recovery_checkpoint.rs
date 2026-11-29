//! Keeping and replacing a session's durable state under the write lock the
//! prompt worker holds while it runs.

use async_trait::async_trait;
use thiserror::Error;
use trogonai_harness_agent::runtime_deps::{CheckpointNotKept, RecoveryCheckpointStore, SessionWriterCheck};
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::durable_state::RecoveryCheckpoint;
use trogonai_harness_session::event_log::{Event, EventLogError, RecoveryCheckpointSet};
use trogonai_harness_session::loaded_writable::LoadedWritableError;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_session::{DurableHistory, DurableSessionState, ReplacementReason};
use trogonai_harness_types::UnixMillis;

use crate::active_session::ActiveSessionState;
use crate::prompt::context::AcpContext;

/// Why a session's recovery checkpoint could not be kept.
#[derive(Debug, Error)]
pub enum RecoveryCheckpointError {
    /// The session has nowhere to write to: a wasm host, or a native session
    /// between opening its log and adopting a store.
    #[error("the session has no writable log")]
    Unavailable,
    /// The runtime's history no longer describes a context window the
    /// session's own record can stand for.
    #[error("the session's history could not be written as it stands")]
    InvalidHistory,
    /// The directory refused or lost the write.
    #[error(transparent)]
    Commit(#[from] CommitError),
}

/// Reads the session's durable state as it stands right now: the writable
/// log's own record, overlaid with what the runtime holds live.
pub(crate) fn current_acp_state(
    active: &ActiveSessionState,
    writable: &NativeWritableSession,
    now: UnixMillis,
) -> Result<DurableSessionState, RecoveryCheckpointError> {
    let mut state = writable.state().clone();
    let runtime = active.runtime.borrow();
    state.history = DurableHistory::restored(runtime.snapshot_history(), runtime.context_history_start())
        .ok_or(RecoveryCheckpointError::InvalidHistory)?;
    state.permission_state = runtime.permissions().clone();
    state.conversation_language = runtime.conversation_language().clone();
    state.updated_at = now;
    Ok(state)
}

/// Writes the whole session down again in place of a shorter frame,
/// dropping or keeping whatever recovery checkpoint it already carried.
pub(crate) async fn commit_acp_state_replacement(
    active: &ActiveSessionState,
    writable: &mut NativeWritableSession,
    clear_recovery_checkpoint: bool,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), RecoveryCheckpointError> {
    let now = UnixMillis::from_system_time(host.clock.now()).unwrap_or(UnixMillis::new(0));
    let mut state = current_acp_state(active, writable, now)?;
    if clear_recovery_checkpoint {
        state.recovery_checkpoint = None;
    }
    writable
        .commit_state_replacement(
            state,
            ReplacementReason::Compaction,
            FailedTailDisposition::RetryExpectedTail,
            options,
            host,
        )
        .await?;
    Ok(())
}

/// Keeps a turn's checkpoint, appending it as its own frame when there is
/// room and folding it into a full state replacement when there is not.
pub(crate) async fn set_recovery_checkpoint(
    active: &ActiveSessionState,
    writable: &mut NativeWritableSession,
    checkpoint: RecoveryCheckpoint,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), RecoveryCheckpointError> {
    let now = UnixMillis::from_system_time(host.clock.now()).unwrap_or(UnixMillis::new(0));
    let appended = writable
        .append_event(
            Event::RecoveryCheckpointSet(Box::new(RecoveryCheckpointSet {
                checkpoint: checkpoint.clone(),
            })),
            now,
            FailedTailDisposition::RetryExpectedTail,
            options,
            host,
        )
        .await;
    match appended {
        Ok(_) => Ok(()),
        Err(CommitError::Format(EventLogError::FrameTooLarge)) => {
            let mut state = current_acp_state(active, writable, now)?;
            state.recovery_checkpoint = Some(checkpoint);
            writable
                .commit_state_replacement(
                    state,
                    ReplacementReason::Compaction,
                    FailedTailDisposition::RetryExpectedTail,
                    options,
                    host,
                )
                .await?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Clears the durable checkpoint when a turn can never recover.
pub(crate) async fn clear_recovery_checkpoint(
    writable: &mut NativeWritableSession,
    options: &Options,
    host: &SessionHost<'_>,
) -> Result<(), RecoveryCheckpointError> {
    if writable.state().recovery_checkpoint.is_none() {
        return Ok(());
    }
    let now = UnixMillis::from_system_time(host.clock.now()).unwrap_or(UnixMillis::new(0));
    writable
        .append_event(
            Event::RecoveryCheckpointCleared,
            now,
            FailedTailDisposition::RetryExpectedTail,
            options,
            host,
        )
        .await
        .map_err(RecoveryCheckpointError::from)?;
    Ok(())
}

#[async_trait(?Send)]
impl<Transport> RecoveryCheckpointStore for AcpContext<Transport> {
    /// Portable sessions use their canonical CAS store, while native sessions retain the
    /// writable-log path.
    async fn set(&self, checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKept> {
        let session = &self.handles().session;
        if session.journal.is_attached() {
            let steers = session.steering.snapshot();
            session
                .journal
                .progress(checkpoint.clone(), &steers)
                .await
                .map_err(|error| CheckpointNotKept::new(format!("portable journal: {error}")))?;
            session.publish_kernel_snapshot(Some(checkpoint));
            return Ok(());
        }
        if checkpoint.disposition == trogonai_harness_session::durable_state::RecoveryCheckpointDisposition::Continuable
        {
            session.publish_kernel_snapshot(Some(checkpoint.clone()));
        }
        let mut log = session.log.lock().await;
        if session.wasm.borrow().is_some() {
            return session
                .history_turn_committer
                .commit_recovery_checkpoint(session, &self.handles().host, Some(checkpoint))
                .await
                .map_err(|error| CheckpointNotKept::new(error.to_string()));
        }
        let Some(writable) = log.as_mut() else {
            return Err(CheckpointNotKept::new(RecoveryCheckpointError::Unavailable.to_string()));
        };
        session.persist_noted_tool_identities(writable).await;
        set_recovery_checkpoint(
            session,
            writable,
            checkpoint,
            &self.handles().host.log_options,
            &self.handles().host.session_host(),
        )
        .await
        .map_err(|error| CheckpointNotKept::new(error.to_string()))
    }

    async fn clear(&self) -> Result<(), CheckpointNotKept> {
        let session = &self.handles().session;
        if session.journal.is_attached() {
            return session
                .journal
                .ready()
                .await
                .map_err(|error| CheckpointNotKept::new(format!("portable journal: {error}")));
        }
        let mut log = session.log.lock().await;
        if session.wasm.borrow().is_some() {
            return session
                .history_turn_committer
                .commit_recovery_checkpoint(session, &self.handles().host, None)
                .await
                .map_err(|error| CheckpointNotKept::new(error.to_string()));
        }
        let Some(writable) = log.as_mut() else {
            return Err(CheckpointNotKept::new(RecoveryCheckpointError::Unavailable.to_string()));
        };
        clear_recovery_checkpoint(
            writable,
            &self.handles().host.log_options,
            &self.handles().host.session_host(),
        )
        .await
        .map_err(|error| CheckpointNotKept::new(error.to_string()))
    }
}

/// An unsaved session has no writer to lose.
#[async_trait(?Send)]
impl<Transport> SessionWriterCheck for AcpContext<Transport> {
    async fn confirm_session_writer(&self) -> Result<(), LoadedWritableError> {
        let mut log = self.handles().session.log.lock().await;
        match log.as_mut() {
            Some(writable) => writable.confirm_writer().await,
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests;
