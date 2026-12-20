//! [`Session::write_action`], [`Session::inspect_action`],
//! [`Session::resize_action`], [`Session::signal_action`] and
//! [`Session::close_action`]: the live halves of the five session actions
//! whose durable-only slices already live in [`super::super::mutations`].

use std::time::Duration;

use trogonai_harness_host::ProcessLineage;
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::terminal_session::{TerminalSessionError, TerminalSize};
use trogonai_harness_types::time::UnixMillis;

use crate::authority::{AllowedControls, AuthorityClaim};
use crate::engine::checkpoint::InvalidEngineCheckpointError;
use crate::input::{ClosePolicy, Signal};
use crate::lifecycle::{Action, Lifecycle};
use crate::render::Dimensions;
use crate::request::WriteIntent;
use crate::result::{
    CloseResult, InspectResult, ResizeResult, SignalResult, StructuredErrorCode, TooManyAcceptedBytesError, WriteResult,
};
use crate::store::durable_session::{OwnerCatalogVerifier, ProfileCapacity, StoreError};
use crate::text::{AuthorityText, CommandText, NotBoundedTextError, ShellPath};
use crate::tmux_session::{BackendSeams as TmuxBackendSeams, CleanupOwnedNamespaceWithEvidenceError, TmuxCommandError};

use super::super::GRACEFUL_CLOSE_MS;
use super::super::mutations::{
    CloseDurableOutcome, ResizeDurableError, RestoreDurableResizeOutcome, RollbackNativeResizeOutcome,
    RollbackTmuxResizeOutcome, WriteDispatchError, WriteTarget, authorize_resize, authorize_signal,
    authorize_write_lease, close_durable_tail, dispatch_write, resize_durable, rollback_native_resize,
    rollback_tmux_resize,
};
use super::super::registry::{RequireCloseCandidateError, require_close_candidate};
use super::super::supported_registry::ActionFaultCode;
use super::super::write_payload::CursorKeyMode;
use super::output::ScreenActionError;
use super::{ProcessIdentityUnavailable, Session, SessionCheckpointError, SessionLost};

/// Why [`Session::write_action`] could not answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WriteActionError {
    /// The claim was not authorized for the lease change or write it asked
    /// for.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The session cannot currently take a write: it is not running, its
    /// input has been quiesced, or it has no live backend.
    #[error("the session cannot currently take a write")]
    InvalidLifecycle,
    /// The backend refused or could not take the write.
    #[error(transparent)]
    Dispatch(#[from] WriteDispatchError),
    /// The backend reported accepting more bytes than the write carried.
    #[error(transparent)]
    Result(#[from] TooManyAcceptedBytesError),
}

/// Why [`Session::inspect_action`] could not answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum InspectActionError {
    /// The claim was not authorized for [`Action::Inspect`].
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The durable record's shell, cwd, or the session's own command is not
    /// bounded text.
    #[error(transparent)]
    NotBoundedText(#[from] NotBoundedTextError),
}

/// Why the backend dispatch inside [`Session::resize_action`] could not
/// deliver the new size.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ResizeDispatchError {
    /// The tmux backend refused or could not take the resize.
    #[error(transparent)]
    Tmux(#[from] TmuxCommandError),
    /// The native pty seam refused or could not take the resize.
    #[error(transparent)]
    Native(#[from] TerminalSessionError),
}

/// Why [`Session::resize_action`] could not answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ResizeActionError {
    /// The claim was not authorized for [`Action::Resize`].
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The session cannot currently be resized: it is neither starting nor
    /// running, or it has no live backend.
    #[error("the session cannot currently be resized")]
    InvalidLifecycle,
    /// The screen is not available to check the new size's capacity
    /// against.
    #[error("the session's screen is not available")]
    ScreenCorrupt,
    /// The engine's checkpoint could not be captured before resizing.
    #[error(transparent)]
    Checkpoint(#[from] InvalidEngineCheckpointError),
    /// The durable resize itself failed.
    #[error(transparent)]
    Durable(#[from] ResizeDurableError),
    /// The backend refused or could not take the resize.
    #[error(transparent)]
    Dispatch(#[from] ResizeDispatchError),
    /// The post-resize checkpoint failed.
    #[error(transparent)]
    SessionCheckpoint(#[from] SessionCheckpointError),
}

/// Why [`Session::signal_action`] could not answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SignalActionError {
    /// The claim was not authorized for [`Action::Signal`].
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The process behind this session could not be confirmed, so the
    /// signal was not delivered.
    #[error("the process identity behind this session could not be confirmed")]
    ProcessIdentityUnavailable(ProcessIdentityUnavailable),
}

/// Why [`Session::close_action`] could not answer.
#[derive(Debug, thiserror::Error)]
pub(crate) enum CloseActionError {
    /// A close was already underway, or the durable store could not decide.
    #[error(transparent)]
    RequireCloseCandidate(#[from] RequireCloseCandidateError),
    /// The tmux namespace could not be cleaned up.
    #[error(transparent)]
    Cleanup(#[from] CleanupOwnedNamespaceWithEvidenceError),
    /// The durable close itself failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The session was lost before its close could be confirmed delivered.
    #[error("the session was lost before it finished closing")]
    Lost(SessionLost),
}

impl ActionFaultCode for WriteActionError {
    /// Neither `Dispatch` (`WriteDispatchError`, wrapping a tmux or native backend failure) nor
    /// `Result` (`TooManyAcceptedBytesError`) has a confirmed reference arm; both fall back to
    /// `.invalid_request`, matching how [`ActionFaultCode for ReadActionError`] already treats
    /// the same `TooManyAcceptedBytesError` shape.
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::InvalidLifecycle => StructuredErrorCode::InvalidLifecycle,
            Self::Dispatch(_) | Self::Result(_) => StructuredErrorCode::InvalidRequest,
        }
    }
}

impl ActionFaultCode for InspectActionError {
    /// `NotBoundedTextError` has no confirmed reference arm and falls back to
    /// `.invalid_request`.
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::NotBoundedText(_) => StructuredErrorCode::InvalidRequest,
        }
    }
}

impl ActionFaultCode for ResizeActionError {
    /// `Checkpoint` (`InvalidEngineCheckpointError`), `Dispatch` (`ResizeDispatchError`, wrapping a
    /// tmux or native backend failure) and `SessionCheckpoint` (`SessionCheckpointError`) have
    /// no confirmed reference arm and fall back to `.invalid_request`. `Durable`
    /// (`ResizeDurableError`) has no `ActionFaultCode` impl of its own, so its two
    /// `StoreError`-carrying variants are delegated to by hand here; `RestoreCheckpoint` and
    /// `InvalidSize` have no confirmed reference arm either and fall back to
    /// `.invalid_request`.
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::InvalidLifecycle => StructuredErrorCode::InvalidLifecycle,
            Self::ScreenCorrupt => StructuredErrorCode::ScreenUnavailable,
            Self::Durable(inner) => match inner {
                ResizeDurableError::Capacity(store) | ResizeDurableError::Durable(store) => store.action_fault_code(),
                ResizeDurableError::RestoreCheckpoint(_) | ResizeDurableError::InvalidSize(_) => {
                    StructuredErrorCode::InvalidRequest
                }
            },
            Self::Checkpoint(_) | Self::Dispatch(_) | Self::SessionCheckpoint(_) => StructuredErrorCode::InvalidRequest,
        }
    }
}

impl ActionFaultCode for SignalActionError {
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::ProcessIdentityUnavailable(_) => StructuredErrorCode::InvalidLifecycle,
        }
    }
}

impl ActionFaultCode for CloseActionError {
    /// `Lost` (`SessionLost`) has no arm in `actionError`'s own switch at
    /// all, the same gap [`super::super::supported_registry::wait`] already
    /// works around for its own `SessionLost` case; this maps it directly to
    /// `StructuredErrorCode::SessionLost` rather than falling into
    /// `.invalid_request`, matching that precedent. `Cleanup`
    /// (`CleanupOwnedNamespaceWithEvidenceError`) has no confirmed
    /// reference arm and falls back to `.invalid_request`.
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::RequireCloseCandidate(error) => error.action_fault_code(),
            Self::Lost(SessionLost) => StructuredErrorCode::SessionLost,
            Self::Cleanup(_) => StructuredErrorCode::InvalidRequest,
        }
    }
}

impl ActionFaultCode for ScreenActionError {
    /// This impl lives here, not in `execute.rs`, for the same module-privacy reason the other
    /// five impls on this page do: `ScreenActionError` is declared in `super::output`, a
    /// private sibling of this module under `session`, and is unreachable by an explicit `impl`
    /// path from outside `session`'s own subtree.
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::Reconstruct(error) => error.action_fault_code(),
            Self::Render(error) => error.action_fault_code(),
        }
    }
}

impl Session {
    /// Answers a write request against this session: acquiring, releasing,
    /// or revoking the write lease, or delivering a payload to whichever
    /// backend the session runs.
    ///
    /// # Errors
    ///
    /// See [`WriteActionError`].
    pub(crate) async fn write_action(
        &mut self,
        intent: WriteIntent,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        tmux_seams: &TmuxBackendSeams<'_>,
        now: UnixMillis,
    ) -> Result<WriteResult, WriteActionError> {
        let authorization = authorize_write_lease(&mut self.durable, &intent, claim, catalog, processes, now).await?;

        let payload = match intent {
            WriteIntent::Revoke => {
                self.input_quiesced = true;
                let mut facts = self.facts_locked(&authorization);
                facts.next_actions = AllowedControls::NONE;
                return Ok(WriteResult::new(facts, 0)?);
            }
            WriteIntent::Acquire | WriteIntent::Release => {
                let facts = self.facts_locked(&authorization);
                return Ok(WriteResult::new(facts, 0)?);
            }
            WriteIntent::Use(payload) => payload,
        };

        let running = self.lifecycle == Lifecycle::Running;
        let native_ready = !self.input_quiesced && self.native_handle.is_some();
        let tmux_ready = !self.input_quiesced && self.tmux_backend.is_some();
        if !running || (!native_ready && !tmux_ready) {
            return Err(WriteActionError::InvalidLifecycle);
        }

        let accepted_bytes = if let Some(backend) = self.tmux_backend.as_ref() {
            dispatch_write(
                WriteTarget::Tmux {
                    backend,
                    seams: tmux_seams,
                },
                &payload,
            )
            .await?
        } else if let Some(handle) = self.native_handle.as_deref() {
            dispatch_write(
                WriteTarget::Native {
                    handle,
                    cursor_keys: CursorKeyMode::from_application(self.engine.application_cursor_keys),
                },
                &payload,
            )
            .await?
        } else {
            return Err(WriteActionError::InvalidLifecycle);
        };

        let facts = self.facts_locked(&authorization);
        Ok(WriteResult::new(facts, accepted_bytes)?)
    }

    /// Answers an inspect request against this session: its facts, its
    /// shell, cwd and command.
    ///
    /// The contracts wire no longer returns monitors or an event window on inspect.
    ///
    /// # Errors
    ///
    /// See [`InspectActionError`].
    pub(crate) async fn inspect_action(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        now: UnixMillis,
    ) -> Result<InspectResult, InspectActionError> {
        let authorization = self
            .durable
            .authorize(claim, Action::Inspect, catalog, processes, now)
            .await?;

        let record = self.durable.record();
        let shell = ShellPath::new(record.shell.clone())?;
        let cwd = AuthorityText::new(record.cwd.clone())?;
        let command = self.command.clone().map(CommandText::new).transpose()?;

        let facts = self.facts_locked(&authorization);
        Ok(InspectResult {
            session: facts,
            shell,
            cwd,
            command,
        })
    }

    /// Answers a resize request against this session: capacity-checking,
    /// checkpointing, resizing and re-checkpointing the durable session and
    /// its engine, dispatching the new size to whichever backend the
    /// session runs, and rolling every one of those back together if any
    /// step after the durable resize itself fails.
    ///
    /// # Errors
    ///
    /// See [`ResizeActionError`].
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors resizeAction's own breadth of host seams; a seam struct would bundle capabilities only this method uses"
    )]
    pub(crate) async fn resize_action(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        dimensions: Dimensions,
        tmux_seams: &TmuxBackendSeams<'_>,
        profile: &dyn ProfileCapacity,
        now: UnixMillis,
    ) -> Result<ResizeResult, ResizeActionError> {
        let authorization = authorize_resize(&mut self.durable, claim, catalog, processes, now)
            .await
            .map_err(ResizeActionError::Store)?;

        let valid = matches!(self.lifecycle, Lifecycle::Starting | Lifecycle::Running);
        let native_ready = self.native_handle.is_some();
        let tmux_ready = self.tmux_backend.is_some();
        if !valid || (!native_ready && !tmux_ready) {
            return Err(ResizeActionError::InvalidLifecycle);
        }
        if !self.screen_available {
            return Err(ResizeActionError::ScreenCorrupt);
        }

        let previous_dimensions = self.dimensions;
        let previous_checkpoint_payload = self.engine.checkpoint_payload()?;
        let resized_grid = resize_durable(
            &mut self.durable,
            dimensions,
            &previous_checkpoint_payload,
            profile,
            now,
        )
        .await?;

        self.engine = resized_grid;
        self.dimensions = dimensions;

        let dispatch: Result<(), ResizeDispatchError> = if let Some(backend) = self.tmux_backend.as_ref() {
            backend
                .resize(tmux_seams, dimensions)
                .await
                .map_err(ResizeDispatchError::from)
        } else if let Some(handle) = self.native_handle.as_deref() {
            handle
                .resize(TerminalSize::new(dimensions.rows(), dimensions.columns()))
                .await
                .map_err(ResizeDispatchError::from)
        } else {
            // Lifecycle was checked above to hold a backend or a native handle.
            Ok(())
        };
        if let Err(error) = dispatch {
            self.resize_rollback(
                tmux_seams,
                previous_dimensions,
                &previous_checkpoint_payload,
                profile,
                now,
            )
            .await;
            return Err(error.into());
        }

        let applied_cursor = self.durable.output_cursor();
        if let Err(error) = self.checkpoint(applied_cursor, now, profile).await {
            self.resize_rollback(
                tmux_seams,
                previous_dimensions,
                &previous_checkpoint_payload,
                profile,
                now,
            )
            .await;
            return Err(error.into());
        }

        let facts = self.facts_locked(&authorization);
        Ok(ResizeResult {
            session: facts,
            dimensions,
        })
    }

    /// Restores `self`'s engine and durable session to `previous_dimensions`
    /// after a resize's backend dispatch or post-resize checkpoint fails.
    async fn resize_rollback(
        &mut self,
        tmux_seams: &TmuxBackendSeams<'_>,
        previous_dimensions: Dimensions,
        previous_checkpoint_payload: &[u8],
        profile: &dyn ProfileCapacity,
        now: UnixMillis,
    ) {
        let restored = if let Some(backend) = self.tmux_backend.as_ref() {
            match rollback_tmux_resize(
                backend,
                tmux_seams,
                &mut self.durable,
                previous_dimensions,
                previous_checkpoint_payload,
                profile,
                now,
            )
            .await
            {
                RollbackTmuxResizeOutcome::BackendResizeFailed(_) => {
                    self.screen_available = false;
                    return;
                }
                RollbackTmuxResizeOutcome::Restored(outcome) => *outcome,
            }
        } else if let Some(handle) = self.native_handle.as_deref() {
            match rollback_native_resize(
                handle,
                &mut self.durable,
                previous_dimensions,
                previous_checkpoint_payload,
                profile,
                now,
            )
            .await
            {
                RollbackNativeResizeOutcome::HandleResizeFailed(_) => {
                    self.screen_available = false;
                    return;
                }
                RollbackNativeResizeOutcome::Restored(outcome) => *outcome,
            }
        } else {
            return;
        };

        match restored {
            RestoreDurableResizeOutcome::RestoreCheckpointFailed(_)
            | RestoreDurableResizeOutcome::DurableResizeFailed(_) => {
                self.screen_available = false;
            }
            RestoreDurableResizeOutcome::Restored(grid) => {
                self.engine = *grid;
                self.dimensions = previous_dimensions;
                self.screen_available = true;
                let cursor = self.durable.output_cursor();
                let _ = self.checkpoint(cursor, now, profile).await;
            }
        }
    }

    /// Answers a signal request against this session: delivering `signal`
    /// to the recorded child's process tree.
    ///
    /// # Errors
    ///
    /// See [`SignalActionError`].
    pub(crate) async fn signal_action(
        &mut self,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        lineage: &dyn ProcessLineage,
        signal: Signal,
        now: UnixMillis,
    ) -> Result<SignalResult, SignalActionError> {
        let authorization = authorize_signal(&mut self.durable, claim, catalog, processes, now)
            .await
            .map_err(SignalActionError::Store)?;
        let delivered = self
            .signal_terminal_processes(lineage, processes, signal)
            .await
            .map_err(SignalActionError::ProcessIdentityUnavailable)?
            .unwrap_or(false);
        if !delivered {
            return Err(SignalActionError::ProcessIdentityUnavailable(
                ProcessIdentityUnavailable,
            ));
        }
        let facts = self.facts_locked(&authorization);
        Ok(SignalResult { session: facts, signal })
    }

    /// Answers a close request against this session: committing the close
    /// durably, signalling its process tree
    /// according to `policy`, waiting for it to exit, and finalizing its
    /// backend.
    ///
    /// # Errors
    ///
    /// See [`CloseActionError`].
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors closeAction's own breadth of host seams; a seam struct would bundle capabilities only this method uses"
    )]
    pub(crate) async fn close_action(
        handle: &std::rc::Rc<futures_util::lock::Mutex<Self>>,
        claim: &AuthorityClaim,
        catalog: &dyn OwnerCatalogVerifier,
        processes: &dyn BackgroundProcesses,
        lineage: &dyn ProcessLineage,
        policy: ClosePolicy,
        clock: &dyn Clock,
        timer: &dyn Timer,
        tmux_seams: &TmuxBackendSeams<'_>,
        now: UnixMillis,
    ) -> Result<CloseResult, CloseActionError> {
        let close_gate = std::rc::Rc::clone(&handle.lock().await.close_gate);
        let _close = close_gate.lock().await;
        let mut session = handle.lock().await;
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(now);
        let deferred = require_close_candidate(session.durable.begin_close(claim, catalog, processes, now).await)?;
        let _ = deferred;

        session.input_quiesced = true;
        session.close_committed = true;

        let mut still_live = matches!(session.lifecycle, Lifecycle::Starting | Lifecycle::Running);
        let mut force_signal_attempted = false;
        let mut force_tree_complete: Option<bool> = None;
        if still_live {
            let delivered = if matches!(policy, ClosePolicy::Force) {
                match session
                    .signal_terminal_processes(lineage, processes, Signal::Kill)
                    .await
                {
                    Err(ProcessIdentityUnavailable) => {
                        force_signal_attempted = true;
                        session.signal_process(lineage, processes, Signal::Kill).await
                    }
                    Ok(Some(complete)) => {
                        force_signal_attempted = true;
                        force_tree_complete = Some(complete);
                        complete
                    }
                    Ok(None) => false,
                }
            } else {
                session.signal_process(lineage, processes, Signal::Terminate).await
            };
            if !delivered {
                session.mark_lost(now).await;
            }
        }

        if matches!(policy, ClosePolicy::Graceful) && still_live {
            drop(session);
            Self::wait_for_close_exit(handle, clock, timer).await;
            session = handle.lock().await;
            still_live = matches!(session.lifecycle, Lifecycle::Starting | Lifecycle::Running);
            if still_live && !session.signal_process(lineage, processes, Signal::Kill).await {
                session.mark_lost(now).await;
            }
        }

        if still_live {
            drop(session);
            Self::wait_for_close_exit(handle, clock, timer).await;
            session = handle.lock().await;
            still_live = matches!(session.lifecycle, Lifecycle::Starting | Lifecycle::Running);
            if still_live {
                session.mark_lost(now).await;
            }
        }

        session.lifecycle = Lifecycle::Closed;
        session.finalize_backend();
        if let Some(backend) = session.tmux_backend.as_ref() {
            backend.cleanup_checked(tmux_seams).await?;
        }

        let closed_at = UnixMillis::from_system_time(clock.now()).unwrap_or(now);
        match close_durable_tail(
            &mut session.durable,
            force_signal_attempted,
            force_tree_complete,
            closed_at,
        )
        .await?
        {
            CloseDurableOutcome::Lost => Err(CloseActionError::Lost(SessionLost)),
            CloseDurableOutcome::Facts(facts) => Ok(CloseResult { session: facts, policy }),
        }
    }

    async fn wait_for_close_exit(
        handle: &std::rc::Rc<futures_util::lock::Mutex<Self>>,
        clock: &dyn Clock,
        timer: &dyn Timer,
    ) {
        let started = clock.elapsed();
        let ceiling = Duration::from_millis(u64::try_from(GRACEFUL_CLOSE_MS).unwrap_or(0));
        loop {
            if !matches!(handle.lock().await.lifecycle, Lifecycle::Starting | Lifecycle::Running)
                || clock.elapsed().saturating_sub(started) >= ceiling
            {
                return;
            }
            timer.sleep(super::WAIT_POLL).await;
        }
    }
}

#[cfg(test)]
mod tests;
