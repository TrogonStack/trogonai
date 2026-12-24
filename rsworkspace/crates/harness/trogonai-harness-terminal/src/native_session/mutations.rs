//! The durable-only slices of `writeAction`, `resizeAction`, `signalAction`

use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::terminal_session::{TerminalHandle, TerminalSessionError, TerminalSize};
use trogonai_harness_types::time::UnixMillis;

use crate::authority::{AllowedControls, AuthorityClaim};
use crate::engine::checkpoint::InvalidEngineCheckpointError;
use crate::engine::{Grid, InvalidGridSizeError};
use crate::input::WritePayload;
use crate::lifecycle::Action;
use crate::render::Dimensions;
use crate::result::SessionFacts;
use crate::store::durable_session::{DurableSession, OwnerCatalogVerifier, ProfileCapacity, StoreError};
use crate::store::proof::Authorization;
use crate::tmux_session::{
    Backend as TmuxBackend, BackendSeams as TmuxBackendSeams, InspectPaneError, TmuxCommandError, WriteTmuxBufferError,
};

use super::recovery::force_close_signal_incomplete;
use super::write_payload::{CursorKeyMode, encode_write_payload, follows_cursor_key_mode};
use crate::request::WriteIntent;

/// Resolves what `intent` asks of a session's write lease.
///
/// That field is private to `session.rs`; on a successful `Revoke` result here,
/// `Session::drive` is responsible for setting it.
///
/// # Errors
///
/// A [`StoreError`] when `claim` is not authorized for the lease change
/// `intent` asks for, or the change itself fails.
pub(crate) async fn authorize_write_lease(
    durable: &mut DurableSession,
    intent: &crate::request::WriteIntent,
    claim: &AuthorityClaim,
    catalog: &dyn OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> Result<Authorization, StoreError> {
    match intent {
        WriteIntent::Acquire => durable.acquire_write_lease(claim, catalog, processes, now).await,
        WriteIntent::Release => durable.release_write_lease(claim, catalog, processes, now).await,
        WriteIntent::Use(_) => durable.authorize_write(claim, catalog, processes, now).await,
        WriteIntent::Revoke => {
            let authorization = durable.authorize(claim, Action::Close, catalog, processes, now).await?;
            durable.revoke_claim(claim, catalog, processes, now).await?;
            Ok(authorization)
        }
    }
}

/// Which backend [`dispatch_write`] writes to.
pub(crate) enum WriteTarget<'a> {
    /// The session runs under tmux.
    Tmux {
        /// The tmux backend to write through.
        backend: &'a TmuxBackend,
        /// The seams `backend` needs to run a tmux command.
        seams: &'a TmuxBackendSeams<'a>,
    },
    /// The session runs its own native pty.
    Native {
        /// The pty to write to.
        handle: &'a dyn TerminalHandle,
        /// What the program in it last asked the cursor keys to send.
        cursor_keys: CursorKeyMode,
    },
}

/// Why [`dispatch_write`] could not deliver `payload`.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WriteDispatchError {
    /// The tmux backend refused or could not take the write.
    #[error(transparent)]
    Tmux(#[from] WriteTmuxBufferError),
    /// tmux could not say which cursor-key mode the pane is in.
    #[error(transparent)]
    Pane(#[from] InspectPaneError),
    /// The native pty seam refused or could not take the write.
    #[error(transparent)]
    Native(#[from] TerminalSessionError),
}

/// Encodes `payload` for the cursor-key mode `target` is in and writes it there, returning how
/// many bytes were accepted.
///
/// tmux holds its pane's mode, so it is asked only when the payload's bytes depend on it.
///
/// # Errors
///
/// A [`WriteDispatchError`] when the backend `target` names refused or could
/// not take the write.
pub(crate) async fn dispatch_write(target: WriteTarget<'_>, payload: &WritePayload) -> Result<u32, WriteDispatchError> {
    let encoded = match target {
        WriteTarget::Tmux { backend, seams } => {
            let cursor_keys = if follows_cursor_key_mode(payload) {
                CursorKeyMode::from_application(backend.application_cursor_keys(seams).await?)
            } else {
                CursorKeyMode::Normal
            };
            let encoded = encode_write_payload(payload, cursor_keys);
            let paste = matches!(payload, WritePayload::Paste(_));
            backend.write(seams, &encoded, paste).await?;
            encoded
        }
        WriteTarget::Native { handle, cursor_keys } => {
            let encoded = encode_write_payload(payload, cursor_keys);
            handle.write(&encoded).await?;
            encoded
        }
    };
    Ok(encoded.len() as u32)
}

/// Authorizes `claim` to resize a session.
///
/// # Errors
///
/// A [`StoreError`] when `claim` is not authorized for [`Action::Resize`].
pub(crate) async fn authorize_resize(
    durable: &mut DurableSession,
    claim: &AuthorityClaim,
    catalog: &dyn OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> Result<Authorization, StoreError> {
    durable.authorize(claim, Action::Resize, catalog, processes, now).await
}

/// Why [`resize_durable`] could not resize a session.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ResizeDurableError {
    /// The session, or its profile, has no room for a checkpoint at the new
    /// size.
    #[error("the session has no room for a checkpoint at this size: {0}")]
    Capacity(#[source] StoreError),
    /// `previous_checkpoint_payload` could not be turned back into a
    /// [`Grid`].
    #[error(transparent)]
    RestoreCheckpoint(#[from] InvalidEngineCheckpointError),
    /// The restored grid could not be resized to `dimensions`.
    #[error(transparent)]
    InvalidSize(#[from] InvalidGridSizeError),
    /// The durable session's own resize failed.
    #[error("the durable session's own resize failed: {0}")]
    Durable(#[source] StoreError),
}

/// Resizes the durable half of a session: checks there is room for a
/// checkpoint at `dimensions`, restores and resizes a [`Grid`] from
/// `previous_checkpoint_payload`, and resizes `durable` itself.
///
/// # Errors
///
/// A [`ResizeDurableError`] naming which step failed.
pub(crate) async fn resize_durable(
    durable: &mut DurableSession,
    dimensions: Dimensions,
    previous_checkpoint_payload: &[u8],
    profile: &dyn ProfileCapacity,
    now: UnixMillis,
) -> Result<Grid, ResizeDurableError> {
    durable
        .check_resize_capacity(dimensions)
        .map_err(ResizeDurableError::Capacity)?;
    let mut resized = Grid::restore_checkpoint(previous_checkpoint_payload)?;
    resized.resize(dimensions.columns(), dimensions.rows())?;
    durable
        .resize(dimensions, now, profile)
        .await
        .map_err(ResizeDurableError::Durable)?;
    Ok(resized)
}

/// What became of restoring a session's screen and durable size after a
/// resize could not be completed.
pub(crate) enum RestoreDurableResizeOutcome {
    /// `checkpoint_payload` could not be turned back into a [`Grid`].
    RestoreCheckpointFailed(InvalidEngineCheckpointError),
    /// The durable session's own resize back to `dimensions` failed.
    DurableResizeFailed(StoreError),
    /// Both steps succeeded. Boxed: `Grid` is far larger than this enum's other variants,
    /// matching this crate's existing convention for a large enum payload (`message.rs`,
    /// `request.rs`, `result.rs`).
    Restored(Box<Grid>),
}

/// Restores a session's engine and durable size to `dimensions` from
/// `checkpoint_payload`, after a live resize step could not go through.
pub(crate) async fn restore_durable_resize(
    durable: &mut DurableSession,
    dimensions: Dimensions,
    checkpoint_payload: &[u8],
    profile: &dyn ProfileCapacity,
    now: UnixMillis,
) -> RestoreDurableResizeOutcome {
    let restored = match Grid::restore_checkpoint(checkpoint_payload) {
        Ok(grid) => grid,
        Err(error) => return RestoreDurableResizeOutcome::RestoreCheckpointFailed(error),
    };
    match durable.resize(dimensions, now, profile).await {
        Ok(()) => RestoreDurableResizeOutcome::Restored(Box::new(restored)),
        Err(error) => RestoreDurableResizeOutcome::DurableResizeFailed(error),
    }
}

/// What became of retrying a tmux resize during rollback.
pub(crate) enum RollbackTmuxResizeOutcome {
    /// The retried `backend.resize` call itself failed.
    BackendResizeFailed(TmuxCommandError),
    /// The retry succeeded; this is what came of restoring the session's
    /// engine and durable size that followed. Boxed to keep this enum's
    /// variants close in size, matching this crate's existing convention.
    Restored(Box<RestoreDurableResizeOutcome>),
}

/// Retries a tmux resize to `dimensions` during rollback, restoring the
/// session's engine and durable size on success.
///
/// Unlike the native rollback path (see this module's doc comment), both of this function's
/// steps only need `backend`, `seams` and `durable`, none of which are live `Session` state, so
/// the whole reference function is one real call here rather than a documented sequence
/// `Session::drive` runs.
pub(crate) async fn rollback_tmux_resize(
    backend: &TmuxBackend,
    seams: &TmuxBackendSeams<'_>,
    durable: &mut DurableSession,
    dimensions: Dimensions,
    checkpoint_payload: &[u8],
    profile: &dyn ProfileCapacity,
    now: UnixMillis,
) -> RollbackTmuxResizeOutcome {
    if let Err(error) = backend.resize(seams, dimensions).await {
        return RollbackTmuxResizeOutcome::BackendResizeFailed(error);
    }
    RollbackTmuxResizeOutcome::Restored(Box::new(
        restore_durable_resize(durable, dimensions, checkpoint_payload, profile, now).await,
    ))
}

/// What became of retrying a native resize during rollback.
pub(crate) enum RollbackNativeResizeOutcome {
    /// The retried [`TerminalHandle::resize`] call itself failed.
    HandleResizeFailed(TerminalSessionError),
    /// The retry succeeded; this is what came of restoring the session's
    /// engine and durable size that followed.
    Restored(Box<RestoreDurableResizeOutcome>),
}

/// Retries a native resize to `dimensions` during rollback, restoring the
/// session's engine and durable size on success.
pub(crate) async fn rollback_native_resize(
    handle: &dyn TerminalHandle,
    durable: &mut DurableSession,
    dimensions: Dimensions,
    checkpoint_payload: &[u8],
    profile: &dyn ProfileCapacity,
    now: UnixMillis,
) -> RollbackNativeResizeOutcome {
    if let Err(error) = handle
        .resize(TerminalSize::new(dimensions.rows(), dimensions.columns()))
        .await
    {
        return RollbackNativeResizeOutcome::HandleResizeFailed(error);
    }
    RollbackNativeResizeOutcome::Restored(Box::new(
        restore_durable_resize(durable, dimensions, checkpoint_payload, profile, now).await,
    ))
}

/// Authorizes `claim` to signal a session.
///
/// # Errors
///
/// A [`StoreError`] when `claim` is not authorized for [`Action::Signal`].
pub(crate) async fn authorize_signal(
    durable: &mut DurableSession,
    claim: &AuthorityClaim,
    catalog: &dyn OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> Result<Authorization, StoreError> {
    durable.authorize(claim, Action::Signal, catalog, processes, now).await
}

/// What a close finished as, once its durable tail ran.
pub(crate) enum CloseDurableOutcome {
    /// A force signal was sent, and the process tree it targeted never finished answering it.
    Lost,
    /// The close completed cleanly.
    Facts(SessionFacts),
}

/// Finishes a session's close on the durable side, once every live step
/// ahead of it has run.
///
/// Everything ahead of this in `closeAction`, namely
/// [`super::registry::require_close_candidate`]'s own translation of `begin_close`'s outcome,
/// stopping the monitor owner, the graceful- and force-close poll loops, delivering the force
/// signal and tracking whether every descendant answered it, and moving `session.lifecycle` to
/// `.closed`, reads or writes live `Session` state this file does not have, so
/// `force_signal_attempted` and `force_tree_complete` arrive here already resolved by
/// `Session::drive` rather than recomputed.
///
/// # Errors
///
/// A [`StoreError`] when `durable.finish_close` itself fails.
pub(crate) async fn close_durable_tail(
    durable: &mut DurableSession,
    force_signal_attempted: bool,
    force_tree_complete: Option<bool>,
    now: UnixMillis,
) -> Result<CloseDurableOutcome, StoreError> {
    durable.finish_close(now).await?;
    if force_signal_attempted && force_close_signal_incomplete(force_tree_complete) {
        return Ok(CloseDurableOutcome::Lost);
    }
    let mut facts = durable.facts();
    facts.next_actions = AllowedControls::NONE;
    Ok(CloseDurableOutcome::Facts(facts))
}

#[cfg(test)]
mod tests;
