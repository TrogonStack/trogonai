//! Keeping and replacing a session's durable state under the write lock the
//! prompt worker holds while it runs.

use async_trait::async_trait;
use thiserror::Error;
use trogonai_harness_agent::runtime_deps::{CheckpointNotKept, RecoveryCheckpointStore, SessionWriterCheck};
use trogonai_harness_session::NativeWritableSession;
use trogonai_harness_session::durable_state::{RecoveryCheckpoint, RecoveryCheckpointDisposition};
use trogonai_harness_session::event_log::{Event, EventLogError, RecoveryCheckpointSet};
use trogonai_harness_session::loaded_writable::LoadedWritableError;
use trogonai_harness_session::log::{FailedTailDisposition, Options};
use trogonai_harness_session::writable::SessionHost;
use trogonai_harness_session::writable::commit::CommitError;
use trogonai_harness_session::{DurableHistory, DurableSessionState, ReplacementReason, reanswer_call};
use trogonai_harness_types::execution::{ExecutionMemory, PersistedSteering};
use trogonai_harness_types::{ToolCallId, UnixMillis};

use crate::active_session::ActiveSessionState;
use crate::history_turn_committer::HistoryTurnCommitError;
use crate::prompt::context::AcpContext;
use crate::server::ServerHost;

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
    failed_tail: FailedTailDisposition,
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
            failed_tail,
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
                .commit_state_replacement(state, ReplacementReason::Compaction, failed_tail, options, host)
                .await?;
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// Adds guidance a turn accepted but had not placed to what the turn did,
/// after everything it had done by then.
pub(crate) fn append_steers(execution: &mut ExecutionMemory, texts: Vec<String>) {
    let after_tool_steps = execution.tool_steps.len();
    execution.steering.extend(
        texts
            .into_iter()
            .map(|text| PersistedSteering::new(text, after_tool_steps)),
    );
}

/// Why an accepted steer could not be saved with the turn it joins.
#[derive(Debug, Error)]
pub(crate) enum SteerNotKeptError {
    /// A commit holds the session's log. The turn that commit belongs to is
    /// not driven while a request is answered, so waiting could never end.
    #[error("the session is being written; send the steer again")]
    Busy,
    /// The checkpoint carrying it was not written.
    #[error(transparent)]
    Write(#[from] CheckpointWriteError),
}

/// Why a checkpoint did not reach where its session is stored.
#[derive(Debug, Error)]
pub(crate) enum CheckpointWriteError {
    /// The session's log refused or lost the write.
    #[error(transparent)]
    Log(#[from] RecoveryCheckpointError),
    /// The portable session's store refused or lost the write.
    #[error(transparent)]
    Portable(#[from] HistoryTurnCommitError),
}

/// Saves a steer in the running turn's checkpoint, so one answered as queued
/// outlives this process.
///
/// A turn that has not kept a checkpoint yet has not saved its own prompt
/// either; the first one it keeps carries the steer.
///
/// A steer answered with an error is kept out of every later write, so sending
/// it again cannot show it twice.
pub(crate) async fn keep_steer(
    session: &ActiveSessionState,
    host: &ServerHost,
    text: &str,
) -> Result<(), SteerNotKeptError> {
    let mut log = session.log.try_lock().ok_or(SteerNotKeptError::Busy)?;
    let Some(kept) = kept_checkpoint(session, log.as_ref()) else {
        return Ok(());
    };
    let mut steered = kept.clone();
    append_steers(&mut steered.execution, vec![text.to_owned()]);
    let rollback = FailedTailDisposition::RollbackBeforeAdapterContinue;
    let Err(error) = write_checkpoint(session, host, log.as_mut(), steered, rollback).await else {
        return Ok(());
    };
    // A failed write can still have reached storage, and a refused steer must
    // not: what was kept before is written over it. The steer is refused
    // whether or not this lands.
    let _ = write_checkpoint(session, host, log.as_mut(), kept, rollback).await;
    Err(error.into())
}

/// Changes what the kept checkpoint tells a resumed session about `call`,
/// when it tells it `from`.
///
/// Nothing is written when no checkpoint is kept, when it can no longer be
/// resumed, or when it answers `call` some other way.
pub(crate) async fn reanswer_kept_call(
    session: &ActiveSessionState,
    host: &ServerHost,
    call: &ToolCallId,
    from: &str,
    to: &str,
) -> Result<(), CheckpointWriteError> {
    let mut log = session.log.lock().await;
    let Some(mut kept) = kept_checkpoint(session, log.as_ref()) else {
        return Ok(());
    };
    if kept.disposition != RecoveryCheckpointDisposition::Continuable
        || !reanswer_call(&mut kept.execution, call, from, to)
    {
        return Ok(());
    }
    write_checkpoint(
        session,
        host,
        log.as_mut(),
        kept,
        FailedTailDisposition::RetryExpectedTail,
    )
    .await
}

/// The checkpoint the session keeps now, read under its write lock.
pub(crate) fn kept_checkpoint(
    session: &ActiveSessionState,
    log: Option<&NativeWritableSession>,
) -> Option<RecoveryCheckpoint> {
    log.and_then(|writable| writable.state().recovery_checkpoint.clone())
        .or_else(|| {
            session
                .wasm
                .borrow()
                .as_ref()
                .and_then(|wasm| wasm.state.recovery_checkpoint.clone())
        })
}

/// Keeps `checkpoint` wherever the session is stored, under its write lock.
async fn write_checkpoint(
    session: &ActiveSessionState,
    host: &ServerHost,
    log: Option<&mut NativeWritableSession>,
    checkpoint: RecoveryCheckpoint,
    failed_tail: FailedTailDisposition,
) -> Result<(), CheckpointWriteError> {
    if session.wasm.borrow().is_some() {
        session
            .history_turn_committer
            .commit_recovery_checkpoint(session, host, Some(checkpoint))
            .await?;
        return Ok(());
    }
    let writable = log.ok_or(RecoveryCheckpointError::Unavailable)?;
    session.persist_noted_tool_identities(writable).await;
    set_recovery_checkpoint(
        session,
        writable,
        checkpoint,
        failed_tail,
        &host.log_options,
        &host.session_host(),
    )
    .await?;
    Ok(())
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
    async fn set(&self, mut checkpoint: RecoveryCheckpoint) -> Result<(), CheckpointNotKept> {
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
        self.keep_prompt_identity(&mut checkpoint.user, None);
        if checkpoint.disposition == trogonai_harness_session::durable_state::RecoveryCheckpointDisposition::Continuable
        {
            session.publish_kernel_snapshot(Some(checkpoint.clone()));
        }
        let mut log = session.log.lock().await;
        // Read under the lock a steer is saved under, so neither write drops the other's.
        append_steers(&mut checkpoint.execution, session.steering.unplaced());
        write_checkpoint(
            session,
            &self.handles().host,
            log.as_mut(),
            checkpoint,
            FailedTailDisposition::RetryExpectedTail,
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
