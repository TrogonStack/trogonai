//! # What this needed beyond `RegistrySeams`
//!
//! Same reasoning as [`super::start`]: `lineage`
//! is needed only by [`Session::recover_tmux`]'s own
//! [`RecoverTmuxSeams`], and `profile: &mut ProfileStore` only by
//! `register_resident`/`unregister_resident`, so neither earns a
//! place on [`super::super::registry::RegistrySeams`] itself (see that
//! struct's own doc comment on why it stops short of carrying every seam
//! some caller eventually needs).
//!
//! # Divergence: a session's resident registration is never orphaned
//!
//! # `Session::drive` is queued from the surviving path
//!
//! The `remains_live == true` path now hands [`Session::drive`]'s future to
//! the host the same way [`super::start`]'s own `Started` path does: a
//! clone of the working handle, moved into an `async move` block boxed as
//! `Pin<Box<dyn Future<Output = ()> + 'host>>`, queued with
//! `registry.seams.session_driver.drive(..)` (a plain synchronous call that
//! never awaits, safe from inside this function's own locks).
//!
//! Every [`super::super::session::DriveSeams`] field this needs is already
//! `'host`-scoped off `registry.seams`, including `processes`, read as
//! `registry.seams.tmux.background_processes`, the same as every other seam
//! this function reads at the top.

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use futures_util::lock::Mutex;

use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::process_lineage::ProcessLineage;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_workspace::{WorkspaceRoot, WorkspaceRootError};

use crate::store::durable_session::DurableSession;
use crate::store::profile_store::{ProfileStore, ResidentDurable};
use crate::tmux_session::{BackendSeams as TmuxBackendSeams, CleanupOwnedNamespaceWithEvidenceError};

use super::super::registry::{SharedWorkTracker, SupportedRegistry};
use super::super::session::{DriveSeams, InitRecoveredError, RecoverTmuxError, RecoverTmuxSeams, Session};
use super::SessionHandle;

/// Why [`recover_tmux`] could not finish rebuilding a session from disk.
#[derive(Debug, thiserror::Error)]
pub enum RecoverTmuxAttemptError {
    /// [`Session::init_recovered`] could not rebuild the session at all.
    #[error(transparent)]
    InitRecovered(#[from] InitRecoveredError),
    /// The recovered execution scope's own workspace root is not one
    /// [`WorkspaceRoot`] accepts.
    #[error(transparent)]
    Workspace(#[from] WorkspaceRootError),
    /// The session table has no room for a session recovering from disk.
    #[error("the session table has no room for a recovering session")]
    CapacityExceeded,
    /// [`Session::recover_tmux`] failed with something other than a
    /// recognized, already-cleaned-up loss of the recording itself.
    #[error(transparent)]
    Recovery(#[from] RecoverTmuxError),
    /// A definitive recovery loss could not even be cleaned up.
    #[error(transparent)]
    Cleanup(#[from] CleanupOwnedNamespaceWithEvidenceError),
}

/// Rebuilds one recovered [`DurableSession`] into a live, resident
/// [`Session`], or tears the attempt back down.
///
/// # Errors
///
/// [`RecoverTmuxAttemptError`] when the session could not be rebuilt at all, the table has no
/// room for it, or [`Session::recover_tmux`] failed with something this could not resolve on
/// its own.
pub(crate) async fn recover_tmux<'host>(
    registry: &mut SupportedRegistry<'host>,
    profile: &mut ProfileStore,
    durable: DurableSession,
    lineage: &'host dyn ProcessLineage,
    now: UnixMillis,
) -> Result<(), RecoverTmuxAttemptError> {
    let timer = registry.seams.timer;
    let clock = registry.seams.clock;
    let profile_capacity = registry.seams.profile_capacity;
    let running_executable = registry.seams.running_executable;
    let tmux = registry.seams.tmux;
    let environment = registry.seams.environment;
    let session_driver = registry.seams.session_driver;
    let durable_root = registry.seams.durable_root.clone();
    let transport_root = registry.seams.transport_root.clone();
    let tracker = registry.seams.tracker.clone();

    let (session, execution_scope) =
        Session::init_recovered(Box::new(SharedWorkTracker(tracker)), durable, now).await?;

    let _workspace_root = WorkspaceRoot::new(execution_scope.workspace_root)?;

    let session_id = session.session_id();
    let session_handle: SessionHandle = Rc::new(Mutex::new(session));
    let resident: Rc<Mutex<dyn ResidentDurable>> = session_handle.clone();
    profile.register_resident(session_id.clone(), resident);
    let working_handle = session_handle.clone();

    let reservation = match registry.reserve(session_handle).await {
        Some(reservation) => reservation,
        None => {
            profile.unregister_resident(&session_id);
            abandon_unreserved_attempt(working_handle, tmux).await;
            return Err(RecoverTmuxAttemptError::CapacityExceeded);
        }
    };
    debug_assert!(
        reservation.evicted.is_none(),
        "recovery runs before anything else can occupy or evict a slot"
    );

    let mut guard = working_handle.lock().await;
    guard.mark_live();

    let mut seams = RecoverTmuxSeams {
        timer,
        clock,
        profile: profile_capacity,
        lineage,
        tmux,
    };
    let outcome = guard
        .recover_tmux(&durable_root, &transport_root, running_executable, &mut seams, now)
        .await;

    let remains_live = match outcome {
        Ok(remains_live) => remains_live,
        Err(error) => {
            guard.mark_not_live();
            if !error.is_definitive_recovery_loss() {
                drop(guard);
                discard_recovery_attempt(
                    registry,
                    profile,
                    &session_id,
                    reservation.index,
                    working_handle,
                    tmux,
                    timer,
                )
                .await;
                return Err(error.into());
            }
            if let Err(cleanup_error) = guard.cleanup_definitive_tmux_recovery_attempt(tmux).await {
                drop(guard);
                discard_recovery_attempt(
                    registry,
                    profile,
                    &session_id,
                    reservation.index,
                    working_handle,
                    tmux,
                    timer,
                )
                .await;
                return Err(cleanup_error.into());
            }
            guard.mark_lost(now).await;
            drop(guard);
            discard_recovery_attempt(
                registry,
                profile,
                &session_id,
                reservation.index,
                working_handle,
                tmux,
                timer,
            )
            .await;
            return Ok(());
        }
    };

    if !remains_live {
        guard.mark_not_live();
        drop(guard);
        discard_recovery_attempt(
            registry,
            profile,
            &session_id,
            reservation.index,
            working_handle,
            tmux,
            timer,
        )
        .await;
        return Ok(());
    }

    let processes = registry.seams.tmux.background_processes;
    let drive_session = working_handle.clone();
    let drive_future: Pin<Box<dyn Future<Output = ()> + 'host>> = Box::pin(async move {
        Session::drive(
            drive_session,
            DriveSeams {
                timer,
                clock,
                processes,
                profile: profile_capacity,
                tmux,
                environment,
                lineage,
            },
        )
        .await;
    });
    session_driver.drive(drive_future);

    drop(guard);
    registry.release_reference(reservation.index, &working_handle);
    Ok(())
}

/// Removes a reserved session from `registry`'s table, unregisters it as a
/// resident, and finishes tearing down its recovery attempt.
async fn discard_recovery_attempt(
    registry: &mut SupportedRegistry<'_>,
    profile: &mut ProfileStore,
    session_id: &SessionId,
    reservation_index: usize,
    session: SessionHandle,
    tmux: &TmuxBackendSeams<'_>,
    timer: &dyn Timer,
) {
    registry.remove_owned(reservation_index, &session, timer).await;
    profile.unregister_resident(session_id);
    abandon_unreserved_attempt(session, tmux).await;
}

/// Unwraps a session nothing else still references and finishes tearing
/// down its recovery attempt.
///
/// Shared by [`discard_recovery_attempt`] (once the table no longer holds
/// its own reference) and [`recover_tmux`]'s own reservation-failure arm
/// (which never reserved a table slot to remove in the first place).
async fn abandon_unreserved_attempt(session: SessionHandle, tmux: &TmuxBackendSeams<'_>) {
    let mut session = Rc::try_unwrap(session)
        .unwrap_or_else(|_| unreachable!("nothing else still holds a reference to this session's attempt"))
        .into_inner();
    session.deinit_recovery_attempt(tmux).await;
}

#[cfg(test)]
mod tests;
