//! Native terminal operations share resident session handles and reopen persisted
//! sessions through the profile store. Async locks retain access to live journal
//! state across awaits without copying it; resident callbacks preserve the active
//! session's ownership when dispatching operations.

use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::lock::Mutex;

use trogonai_harness_host::CancelToken;
use trogonai_harness_host::Clock;
use trogonai_harness_host::Timer;
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::process_lineage::ProcessLineage;
use trogonai_harness_permissions::shell_invocation::InvocationError;
use trogonai_harness_session::layout::generate_session_id;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::time::UnixMillis;

use crate::OwnerCatalogAuthorityClaim;
use crate::authority::{AllowedControls, AuthorityClaim};
use crate::engine::snapshot::InvalidRenderCellError;
use crate::host::Registry;
use crate::lifecycle::{Action, Lifecycle};
use crate::operation::{MissingTerminalAuthorityError, PollStep, Step, TerminalBackend};
use crate::request::{
    ActionRequest, CloseRequest, ListFilters, ReadRequest, ScreenRequest, StartPersistence, StartRequest, StartTarget,
    StartWait, WaitRequest, WriteIntent, WriteRequest,
};
use crate::result::{
    ActionOutcome, ActionResult, CloseResult, ListResult, ReturnOutcome, StructuredErrorCode, WaitResult, WriteResult,
};
use crate::shell::{Backend, ReturnCondition};
use crate::store::durable_session::{CloseCommitOutcome, DurableSession, StoreError};
use crate::store::profile_store::{OpenTerminalError, OwnerCatalogError, ProfileStore, RecoverError, ResidentDurable};
use crate::store::proof::Authorization;
use crate::tmux_session::BackendSeams as TmuxBackendSeams;
use crate::tmux_session::{NamespaceSeams, cleanup_owned_namespace};

use super::actions::{self, ReadActionError, ScreenDurableError};
use super::facts::projected_facts;
use super::registry::{
    self, FinalizeRecoveredCloseBackendError, FinalizeRecoveredNativeCloseError, RequireCloseCandidateError,
    SessionReference, SharedWorkTracker, SupportedRegistry, finalize_recovered_close_backend, require_close_candidate,
};
use super::replay::ReconstructEngineError;
use super::return_outcome_is_terminal;
use super::session::{
    DriveSeams, InitSessionError, LaunchError, LaunchNativeError, LaunchTmuxError, Session, SessionLost,
};
#[cfg(test)]
use trogonai_harness_host::private_root::memory::MemoryPrivateRoots;
#[cfg(test)]
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

/// A resident session, as [`super::registry::SupportedRegistry::find`] hands
/// it back. `registry.rs`'s own alias of the same shape is private to that
/// module; this is a separate, structurally identical alias rather than a
/// visibility change to it.
type SessionHandle = Rc<Mutex<Session>>;

/// Maps each concrete action error to a client-visible [`StructuredErrorCode`].
pub(crate) trait ActionFaultCode {
    /// Which code this error should be reported as.
    fn action_fault_code(&self) -> StructuredErrorCode;
}

impl ActionFaultCode for StoreError {
    /// Covers the `StoreError` variants `actionError`'s switch names a matching `error.*` arm
    /// for.
    ///
    /// - `Cancelled` has no `StoreError` variant at all.
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::InvalidCursor | Self::MissingJournalSegment | Self::CorruptJournalSegment => {
                StructuredErrorCode::CursorGap
            }
            Self::CapacityExceeded => StructuredErrorCode::CapacityExceeded,
            Self::InvalidLifecycle => StructuredErrorCode::InvalidLifecycle,
            Self::AuthorityRevoked
            | Self::ControlDenied(_)
            | Self::ActorRoleMismatch
            | Self::PrincipalMismatch
            | Self::StaleAuthorityGeneration
            | Self::InvalidHolderProof
            | Self::InvalidAuthorityClaim
            | Self::Authority(_) => StructuredErrorCode::AuthorityDenied,
            Self::LeaseConflict => StructuredErrorCode::LeaseConflict,
            _ => StructuredErrorCode::InvalidRequest,
        }
    }
}

impl ActionFaultCode for ReconstructEngineError {
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::Missing
            | Self::Corrupt
            | Self::UnsupportedSchema
            | Self::RetentionEvicted
            | Self::RawGap
            | Self::ResizeUncheckpointed => StructuredErrorCode::ScreenUnavailable,
            Self::InvalidGridSize(_) => StructuredErrorCode::InvalidRequest,
        }
    }
}

impl ActionFaultCode for InvalidRenderCellError {
    fn action_fault_code(&self) -> StructuredErrorCode {
        StructuredErrorCode::InvalidRequest
    }
}

impl ActionFaultCode for ReadActionError {
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Store(error) => error.action_fault_code(),
            Self::Result(_) => StructuredErrorCode::InvalidRequest,
        }
    }
}

impl ActionFaultCode for ScreenDurableError {
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Reconstruct(error) => error.action_fault_code(),
            Self::Render(error) => error.action_fault_code(),
        }
    }
}

impl ActionFaultCode for RequireCloseCandidateError {
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Previous(error) | Self::Indeterminate(error) => error.action_fault_code(),
        }
    }
}

impl ActionFaultCode for OwnerCatalogError {
    /// Neither `Capability` nor `Reconcile` has a confirmed reference arm; both fall into the
    /// shared `.invalid_request` fallback.
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Claim(_) => StructuredErrorCode::AuthorityDenied,
            Self::Capability(_) | Self::Reconcile(_) | Self::Recover(RecoverError::Store(_)) => {
                StructuredErrorCode::InvalidRequest
            }
            Self::Recover(RecoverError::Session(error)) => error.action_fault_code(),
        }
    }
}

/// Turns a raised error into the [`ActionOutcome`] a client sees.
pub(crate) fn action_error<E: ActionFaultCode>(action: Action, session_id: SessionId, error: &E) -> ActionOutcome {
    registry::failure(action, error.action_fault_code(), Some(session_id))
}

/// Names the sessions a caller's [`crate::authority::OwnerCatalogAuthorityClaim`]
/// may see.
pub(crate) async fn list(
    registry: &SupportedRegistry<'_>,
    profile: &ProfileStore,
    filters: &ListFilters,
    processes: &dyn BackgroundProcesses,
    clock: &dyn Clock,
) -> ActionOutcome {
    let Some(owner_authority) = filters.owner_authority.as_ref() else {
        return registry::failure(Action::List, StructuredErrorCode::AuthorityDenied, None);
    };

    if let Err(error) = reconcile_owner(registry, profile, owner_authority, processes, clock).await {
        return action_error(
            Action::List,
            owner_authority.principal.durable_session_id.clone(),
            &error,
        );
    }

    let catalog = match profile.owner_catalog(owner_authority, processes, clock).await {
        Ok(catalog) => catalog,
        Err(error) => {
            return action_error(
                Action::List,
                owner_authority.principal.durable_session_id.clone(),
                &error,
            );
        }
    };

    let mut facts = Vec::new();
    for entry in catalog {
        if let Some(task_id) = filters.task_id.as_ref()
            && task_id.as_str() != owner_authority.principal.durable_session_id.as_str()
        {
            continue;
        }
        if let Some(root) = filters.workspace_root.as_ref()
            && *root != entry.workspace_root
        {
            continue;
        }
        if let Some(lifecycle) = filters.lifecycle
            && lifecycle != entry.facts.lifecycle
        {
            continue;
        }
        if let Some(backend) = filters.backend
            && backend != entry.facts.backend
        {
            continue;
        }
        facts.push(projected_facts(entry.facts, &entry.authorization));
    }

    match ListResult::new(facts) {
        Ok(result) => ActionOutcome::Success(ActionResult::List(result)),
        Err(_too_many) => registry::failure(Action::List, StructuredErrorCode::CapacityExceeded, None),
    }
}

/// Why [`reconcile_owner`] could not settle one owner's sessions.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ReconcileOwnerError {
    /// The owner's sessions could not be read or repaired.
    #[error(transparent)]
    Catalog(#[from] OwnerCatalogError),
    /// A recovered session's pending close transaction could not be read.
    #[error("a recovered session's pending close transaction could not be read")]
    CloseCleanupPending(#[source] StoreError),
    /// A recovered session's backend could not be closed.
    #[error(transparent)]
    CloseBackend(#[from] FinalizeRecoveredCloseBackendError),
    /// A recovered session's pending close transaction could not be
    /// finished.
    #[error("a recovered session's pending close transaction could not be finished")]
    FinishClose(#[source] StoreError),
}

impl ActionFaultCode for ReconcileOwnerError {
    fn action_fault_code(&self) -> StructuredErrorCode {
        match self {
            Self::Catalog(error) => error.action_fault_code(),
            Self::CloseCleanupPending(error) | Self::FinishClose(error) => error.action_fault_code(),
            Self::CloseBackend(FinalizeRecoveredCloseBackendError::Native(
                FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable,
            )) => StructuredErrorCode::InvalidLifecycle,
            Self::CloseBackend(_) => StructuredErrorCode::InvalidRequest,
        }
    }
}

/// Records the sessions of `claim`'s earlier, now gone, the runtime process
/// instances as lost and finishes their interrupted closes. Sessions of a
/// running instance, including this one, and sessions this table holds are
/// left untouched.
///
/// # Errors
///
/// [`ReconcileOwnerError`] with the first failure, unchanged. A close that
/// could not be finished keeps its durable close transaction, so the next
/// reconciliation retries it.
pub(crate) async fn reconcile_owner(
    registry: &SupportedRegistry<'_>,
    profile: &ProfileStore,
    claim: &OwnerCatalogAuthorityClaim,
    processes: &dyn BackgroundProcesses,
    clock: &dyn Clock,
) -> Result<(), ReconcileOwnerError> {
    let held = registry.held_session_ids().await;
    let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
    let mut recovered = profile
        .reconcile_owner(
            claim,
            &registry.seams.host_identity,
            &|terminal_id| held.contains(terminal_id),
            now,
            processes,
        )
        .await?;
    let namespace_seams = namespace_seams(registry.seams.tmux);
    for durable in &mut recovered.sessions {
        if !durable
            .close_cleanup_pending()
            .await
            .map_err(ReconcileOwnerError::CloseCleanupPending)?
        {
            continue;
        }
        finalize_recovered_close_backend(
            &namespace_seams,
            &registry.seams.durable_root,
            &registry.seams.transport_root,
            durable.record(),
        )
        .await?;
        durable
            .finish_close(now)
            .await
            .map_err(ReconcileOwnerError::FinishClose)?;
    }
    Ok(())
}

fn namespace_seams<'a>(tmux: &'a TmuxBackendSeams<'_>) -> NamespaceSeams<'a> {
    NamespaceSeams {
        files: tmux.files,
        processes: tmux.processes,
        background_processes: tmux.background_processes,
        roots: tmux.roots,
        listeners: tmux.listeners,
        clock: tmux.clock,
        timer: tmux.timer,
        environment: tmux.environment,
        tracer: tmux.tracer,
    }
}

/// Reads what a session has written, if its request's claim is authorized to.
///
/// The caller supplies resident access so the read uses the active session's
/// owned durable state through the [`SessionHandle`] returned by the registry.
pub(crate) async fn read<F, Fut>(
    registry: &mut SupportedRegistry<'_>,
    profile: &mut ProfileStore,
    request: &ReadRequest,
    catalog: &dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
    resident_read: F,
) -> ActionOutcome
where
    F: FnOnce(SessionHandle) -> Fut,
    Fut: Future<Output = ActionOutcome>,
{
    if let Some(reference) = registry.find(&request.session_id).await {
        let outcome = resident_read(Rc::clone(&reference.session)).await;
        registry.release_reference(reference.index, &reference.session);
        return outcome;
    }

    let handle = match profile.open_terminal(&request.session_id).await {
        Ok(handle) => handle,
        Err(_error) => {
            return registry::failure(
                Action::Read,
                StructuredErrorCode::SessionNotFound,
                Some(request.session_id.clone()),
            );
        }
    };
    let Some(claim) = request.authority.as_ref() else {
        profile.release_terminal(&request.session_id);
        return registry::failure(
            Action::Read,
            StructuredErrorCode::AuthorityDenied,
            Some(request.session_id.clone()),
        );
    };

    let outcome = {
        let mut guard = handle.lock().await;
        match actions::read_action(guard.durable_mut(), request.cursor, claim, catalog, processes, now).await {
            Ok(result) => ActionOutcome::Success(ActionResult::Read(Box::new(result))),
            Err(error) => action_error(Action::Read, request.session_id.clone(), &error),
        }
    };
    profile.release_terminal(&request.session_id);
    outcome
}

/// Reconstructs and returns a session's screen, if its request's claim is
/// authorized to.
///
/// As with [`read`], the caller supplies access to the resident session's state.
pub(crate) async fn screen<F, Fut>(
    registry: &mut SupportedRegistry<'_>,
    profile: &mut ProfileStore,
    request: &ScreenRequest,
    catalog: &dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
    resident_screen: F,
) -> ActionOutcome
where
    F: FnOnce(SessionHandle) -> Fut,
    Fut: Future<Output = ActionOutcome>,
{
    if let Some(reference) = registry.find(&request.session_id).await {
        let outcome = resident_screen(Rc::clone(&reference.session)).await;
        registry.release_reference(reference.index, &reference.session);
        return outcome;
    }

    let handle = match profile.open_terminal(&request.session_id).await {
        Ok(handle) => handle,
        Err(_error) => {
            return registry::failure(
                Action::Screen,
                StructuredErrorCode::SessionNotFound,
                Some(request.session_id.clone()),
            );
        }
    };
    let Some(claim) = request.authority.as_ref() else {
        profile.release_terminal(&request.session_id);
        return registry::failure(
            Action::Screen,
            StructuredErrorCode::AuthorityDenied,
            Some(request.session_id.clone()),
        );
    };

    let mut guard = handle.lock().await;
    let authorization = match guard
        .durable_mut()
        .authorize(claim, Action::Screen, catalog, processes, now)
        .await
    {
        Ok(authorization) => authorization,
        Err(error) => {
            let outcome = action_error(Action::Screen, request.session_id.clone(), &error);
            drop(guard);
            profile.release_terminal(&request.session_id);
            return outcome;
        }
    };

    let outcome = match actions::screen_durable(guard.durable_mut(), &authorization, now).await {
        Ok(result) => ActionOutcome::Success(ActionResult::Screen(Box::new(result))),
        Err(error) => action_error(Action::Screen, request.session_id.clone(), &error),
    };
    drop(guard);
    profile.release_terminal(&request.session_id);
    outcome
}

/// Closes a session, if its request's claim is authorized to.
pub(crate) async fn close<F, Fut>(
    registry: &mut SupportedRegistry<'_>,
    profile: &mut ProfileStore,
    request: &CloseRequest,
    catalog: &dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
    resident_close: F,
) -> ActionOutcome
where
    F: FnOnce(SessionHandle) -> Fut,
    Fut: Future<Output = ActionOutcome>,
{
    if let Some(reference) = registry.find(&request.session_id).await {
        let outcome = resident_close(Rc::clone(&reference.session)).await;
        registry.release_reference(reference.index, &reference.session);
        return outcome;
    }

    let handle = match profile.open_terminal(&request.session_id).await {
        Ok(handle) => handle,
        Err(_error) => {
            return registry::failure(
                Action::Close,
                StructuredErrorCode::SessionNotFound,
                Some(request.session_id.clone()),
            );
        }
    };
    let Some(claim) = request.authority.as_ref() else {
        profile.release_terminal(&request.session_id);
        return registry::failure(
            Action::Close,
            StructuredErrorCode::AuthorityDenied,
            Some(request.session_id.clone()),
        );
    };

    let mut guard = handle.lock().await;
    let commit_outcome: CloseCommitOutcome = guard.durable_mut().begin_close(claim, catalog, processes, now).await;
    if let Err(error) = require_close_candidate(commit_outcome) {
        let outcome = action_error(Action::Close, request.session_id.clone(), &error);
        drop(guard);
        profile.release_terminal(&request.session_id);
        return outcome;
    }

    if let Err(error) = guard.durable_mut().finish_close(now).await {
        let outcome = action_error(Action::Close, request.session_id.clone(), &error);
        drop(guard);
        profile.release_terminal(&request.session_id);
        return outcome;
    }

    let mut facts = guard.durable_mut().facts();
    drop(guard);
    facts.next_actions = AllowedControls::NONE;
    profile.release_terminal(&request.session_id);
    ActionOutcome::Success(ActionResult::Close(Box::new(CloseResult {
        session: facts,
        policy: request.policy,
    })))
}

/// Why [`cancel_authorized`] could not cancel a session's pending action.
#[derive(Debug, thiserror::Error)]
#[allow(missing_docs)]
pub enum CancelAuthorizedError {
    /// The session could not be opened off disk.
    #[error(transparent)]
    Open(#[from] OpenTerminalError),
    /// The cancellation itself failed.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Cancels whatever a session's current holder is waiting on.
#[expect(
    clippy::too_many_arguments,
    reason = "Explicit host seams preserve ownership boundaries at the call site."
)]
pub(crate) async fn cancel_authorized<F, Fut>(
    registry: &mut SupportedRegistry<'_>,
    profile: &mut ProfileStore,
    session_id: &SessionId,
    claim: &AuthorityClaim,
    catalog: &dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
    resident_cancel: F,
) -> Result<(), CancelAuthorizedError>
where
    F: FnOnce(SessionHandle) -> Fut,
    Fut: Future<Output = Result<(), StoreError>>,
{
    if let Some(reference) = registry.find(session_id).await {
        let outcome = resident_cancel(Rc::clone(&reference.session)).await;
        registry.release_reference(reference.index, &reference.session);
        return outcome.map_err(CancelAuthorizedError::from);
    }

    let handle = profile.open_terminal(session_id).await?;
    let outcome = {
        let mut guard = handle.lock().await;
        guard.durable_mut().cancel_claim(claim, catalog, processes, now).await
    };
    profile.release_terminal(session_id);
    outcome.map_err(CancelAuthorizedError::from)
}

/// The [`StructuredErrorCode`] a failed [`Session::init`] should be reported
/// as.
fn init_failure_code(error: &InitSessionError) -> StructuredErrorCode {
    match error {
        InitSessionError::Shell(InvocationError::MissingLoginShell) => StructuredErrorCode::ShellUnavailable,
        InitSessionError::Shell(InvocationError::RelativeShellPath | InvocationError::UnsupportedShell) => {
            StructuredErrorCode::InvalidRequest
        }
        InitSessionError::Store(StoreError::CapacityExceeded) => StructuredErrorCode::CapacityExceeded,
        InitSessionError::Store(_) => StructuredErrorCode::AuthorityDenied,
    }
}

/// The [`StructuredErrorCode`] a failed [`Session::launch`] should be
/// reported as.
fn launch_failure_code(error: &LaunchError) -> StructuredErrorCode {
    match error {
        LaunchError::Native(LaunchNativeError::Invocation(InvocationError::MissingLoginShell))
        | LaunchError::Tmux(LaunchTmuxError::Invocation(InvocationError::MissingLoginShell)) => {
            StructuredErrorCode::ShellUnavailable
        }
        LaunchError::Native(LaunchNativeError::Invocation(
            InvocationError::RelativeShellPath | InvocationError::UnsupportedShell,
        ))
        | LaunchError::Tmux(LaunchTmuxError::Invocation(
            InvocationError::RelativeShellPath | InvocationError::UnsupportedShell,
        )) => StructuredErrorCode::InvalidRequest,
        _ => StructuredErrorCode::StartupFailed,
    }
}

/// What a poll of a [`Pending`] action still needs, regardless of whether it
/// is a start or a wait: the session it polls, how long to keep polling
/// before giving up, and how long it has polled already.
///
/// Carries `clock`/`timer` rather than leaving them for the caller to supply
/// again: both [`start`] and [`wait`] already closed over the same seams
/// before their loop, so capturing them here is only naming what was already
/// fixed for the lifetime of one action, not adding a new seam.
struct PollState<'host> {
    clock: &'host dyn Clock,
    timer: &'host dyn Timer,
    condition: ReturnCondition,
    ceiling: Duration,
    wait_started: Duration,
}

/// What [`start`] still needs, once it has reserved a session and begun its
/// launch, to finish once polling comes out one way or another.
pub struct PendingStart<'host> {
    reservation_index: usize,
    session_id: SessionId,
    persistence: StartPersistence,
    working_handle: SessionHandle,
    poll: PollState<'host>,
}

/// What [`wait`] still needs, once it has authorized the wait it begins, to
/// finish once polling comes out one way or another.
pub struct PendingWait<'host> {
    reference: SessionReference,
    session_id: SessionId,
    authorization: Authorization,
    poll: PollState<'host>,
}

/// An action begun under registry access that must finish without retaining it.
///
/// [`TerminalBackend::poll_pending`] only ever touches a `Pending`'s own
/// session handle through [`Pending::poll`]: nothing it does reaches back
/// into the registry those handles were reserved or found through, which is
/// exactly what lets `host.rs` drop the registry lock for however long
/// polling takes.
pub enum Pending<'host> {
    /// A start waiting for its return condition, or the safety ceiling.
    Start(PendingStart<'host>),
    /// A wait waiting for its return condition, or the safety ceiling.
    Wait(PendingWait<'host>),
    /// A close retaining its resident reference while the session ends.
    Close(PendingClose<'host>),
}

/// A resident close whose waits hold no registry or session guard.
pub struct PendingClose<'host> {
    _reference: super::registry::OwnedSessionReference,
    future: std::pin::Pin<Box<dyn Future<Output = ActionOutcome> + 'host>>,
}

/// The outcome produced by one pending action.
pub enum Polled {
    /// A Start or Wait condition has finished.
    Return(Result<ReturnOutcome, SessionLost>),
    /// A Close has completed its durable tail.
    Close(ActionOutcome),
}

impl Pending<'_> {
    /// Checks a `Pending` action's condition once, without any registry
    /// lock held.
    ///
    /// Locks only the session's own `Rc<Mutex<Session>>`, briefly, the same
    /// way [`start`] and [`wait`]'s own loops always did; this never holds
    /// that lock across the sleep a caller runs between tries.
    async fn poll(&mut self, cancel: &CancelToken) -> PollStep<Polled> {
        if let Self::Close(pending) = self {
            return PollStep::Done(Polled::Close(pending.future.as_mut().await));
        }
        let (handle, poll) = match self {
            Self::Start(pending) => (&pending.working_handle, &pending.poll),
            Self::Wait(pending) => (&pending.reference.session, &pending.poll),
            Self::Close(_) => unreachable!("close is driven without condition polling"),
        };
        let mut current = handle.lock().await;
        let polled = current
            .wait_for(poll.clock, poll.timer, cancel, Duration::ZERO, &poll.condition)
            .await;
        drop(current);
        if matches!(polled, Ok(ReturnOutcome::SafetyCeiling))
            && poll.clock.elapsed().saturating_sub(poll.wait_started) < poll.ceiling
        {
            PollStep::Continue
        } else {
            PollStep::Done(Polled::Return(polled))
        }
    }
}

/// Starts a new session.
///
/// # What this needed beyond `Session::init`'s own parameters
///
/// [`super::registry::RegistrySeams`] carries every seam `Session::init`,
/// `Session::launch` and
/// [`Session::drive`](crate::native_session::session::Session::drive) need
/// except six: `workspace_root` and `cwd` (mirroring
/// [`crate::native_session::session::DriveSeams`]'s identically-named
/// fields, sourced from [`super::registry::SupportedHostRegistry`]'s own
/// `'host` fields of the same names rather than living on the seam bundle,
/// since they are the caller's per-host constants, not something every
/// registry method needs), `lineage`/`processes` (needed by the
/// launch-failure teardown path's call into [`Session::deinit`], the same as
/// [`deinit`] and [`deinit_recovery_attempt`] already take them, with
/// `processes` also forwarded into [`Session::drive`]'s own
/// `DriveSeams::processes`), and `cancel` (needed only by
/// the final [`Session::wait_for`] call, the same as [`wait`] already takes
/// it). `profile: &mut ProfileStore` is a seventh, taken the same way
/// [`close`] and [`cancel_authorized`] already take it, for
/// `register_resident`/`unregister_resident`/`rollback_unreleased_start`;
/// none of this is something
/// [`super::registry::RegistrySeams::profile_capacity`] (the narrower
/// `&dyn ProfileCapacity` view `Session::init` itself needs) can reach.
///
/// # Handing a launched session's future to the host
///
/// Every [`crate::native_session::session::DriveSeams`] field borrows straight from this
/// function's own `'host`-scoped parameters and seams, which is why `processes` needed an
/// explicit `'host` on this signature rather than the shorter, independent elided lifetimes it
/// had before this future existed.
///
/// # Divergence: a session's resident registration is never orphaned
///
/// This contradicts `register_resident`'s own purpose (tracking exactly the residents a caller
/// can still reach) and is fixed here rather than reproduced: on a failed
/// [`super::registry::SupportedRegistry::reserve`], this unregisters the resident and rolls the
/// durable session back through [`ProfileStore::rollback_unreleased_start`], rather than
/// leaving both the resident entry and its on-disk unreleased-start artifacts behind.
///
/// For a launch that released its child, that resident entry simply leaks. This unregisters the
/// resident on both sub-cases of a failed [`Session::launch`], for the same reason as above.
///
/// # Divergence: the launch-failure teardown is restructured, not reordered
///
/// [`Session::into_durable`]'s own doc comment already resolves why that collapses to an
/// either/or here: a launch that never released its child has not gotten far enough to start a
/// backend or spawn one, so there is nothing live left for [`Session::deinit`] to close, and
/// rolling the unreleased start back through [`Session::into_durable`] is the whole of what
/// cleanup this path needs.
pub(crate) async fn begin_start<'host>(
    registry: &mut SupportedRegistry<'host>,
    profile: &mut ProfileStore,
    request: &StartRequest,
    lineage: &'host dyn ProcessLineage,
    processes: &'host dyn BackgroundProcesses,
    cancel: &CancelToken,
    now: UnixMillis,
) -> Step<Pending<'host>> {
    let Some(persistence) = request.persistence().cloned() else {
        return Step::Done(registry::failure(
            Action::Start,
            StructuredErrorCode::AuthorityDenied,
            None,
        ));
    };
    if cancel.is_cancelled() {
        return Step::Done(registry::failure(Action::Start, StructuredErrorCode::Cancelled, None));
    }

    let capability_mode = registry.seams.capability_mode;
    let configured_login_shell = registry.seams.configured_login_shell;
    let target_os = registry.seams.target_os;
    let options = registry.seams.options;
    let entropy = registry.seams.entropy;
    let clock = registry.seams.clock;
    let timer = registry.seams.timer;
    let profile_capacity = registry.seams.profile_capacity;
    let running_executable = registry.seams.running_executable;
    let terminal_sessions = registry.seams.terminal_sessions;
    let tmux = registry.seams.tmux;
    let environment = registry.seams.environment;
    let host_identity = registry.seams.host_identity.clone();
    let durable_root = registry.seams.durable_root.clone();
    let transport_root = registry.seams.transport_root.clone();
    let tracker = registry.seams.tracker.clone();

    let session_id = generate_session_id(clock, entropy);

    let capability = match profile
        .open_owner_session(&persistence.grant().principal().durable_session_id, capability_mode)
        .await
    {
        Ok(capability) => capability,
        Err(_error) => {
            return Step::Done(registry::failure(
                Action::Start,
                StructuredErrorCode::AuthorityDenied,
                None,
            ));
        }
    };

    let session = match Session::init(
        Box::new(SharedWorkTracker(tracker)),
        capability,
        &host_identity,
        session_id.clone(),
        request,
        persistence.clone(),
        configured_login_shell,
        target_os,
        options,
        entropy,
        profile_capacity,
        now,
    )
    .await
    {
        Ok(session) => session,
        Err(error) => {
            return Step::Done(registry::failure(Action::Start, init_failure_code(&error), None));
        }
    };

    let session_handle: SessionHandle = Rc::new(Mutex::new(session));
    let resident: Rc<Mutex<dyn ResidentDurable>> = session_handle.clone();
    profile.register_resident(session_id.clone(), resident);
    let working_handle = session_handle.clone();

    let reservation = match registry.reserve(session_handle).await {
        Some(reservation) => reservation,
        None => {
            profile.unregister_resident(&session_id);
            let session = Rc::try_unwrap(working_handle)
                .unwrap_or_else(|_| {
                    unreachable!(
                        "reserve and unregister_resident just dropped the only \
                         other references to this session"
                    )
                })
                .into_inner();
            let _ = profile.rollback_unreleased_start(session.into_durable()).await;
            return Step::Done(registry::failure(
                Action::Start,
                StructuredErrorCode::CapacityExceeded,
                None,
            ));
        }
    };

    if let Some(evicted) = reservation.evicted {
        evicted.lock().await.deinit(lineage, processes, tmux).await;
    }

    let wait = match request.target() {
        StartTarget::Shell { wait } => wait.as_ref(),
        StartTarget::Command { wait, .. } => Some(wait),
    };
    let (condition, ceiling) = match wait {
        None | Some(StartWait::Started) => (ReturnCondition::Started, Duration::from_millis(5_000)),
        Some(StartWait::Until { condition, ceiling_ms }) => {
            (condition.clone(), Duration::from_millis(ceiling_ms.get()))
        }
    };

    let mut guard = working_handle.lock().await;
    guard.mark_live();
    let launch = if cancel.is_cancelled() {
        None
    } else {
        Some(
            guard
                .launch(
                    request,
                    &durable_root,
                    &transport_root,
                    running_executable,
                    entropy,
                    target_os,
                    tmux,
                    terminal_sessions,
                )
                .await,
        )
    };
    if let Some(Err(error)) = launch {
        let child_released = guard.child_released();
        if child_released {
            guard.deinit(lineage, processes, tmux).await;
        }
        drop(guard);
        registry.remove_owned(reservation.index, &working_handle, timer).await;
        profile.unregister_resident(&session_id);
        if !child_released {
            let session = Rc::try_unwrap(working_handle)
                .unwrap_or_else(|_| {
                    unreachable!(
                        "remove_owned and unregister_resident just cleared the only \
                         other references to this session"
                    )
                })
                .into_inner();
            let _ = profile.rollback_unreleased_start(session.into_durable()).await;
        }
        return Step::Done(registry::failure(Action::Start, launch_failure_code(&error), None));
    }

    if cancel.is_cancelled() {
        let child_released = guard.child_released();
        guard.abort_start(lineage, processes, tmux).await;
        drop(guard);
        registry.remove_owned(reservation.index, &working_handle, timer).await;
        profile.unregister_resident(&session_id);
        if !child_released {
            let session = Rc::try_unwrap(working_handle)
                .unwrap_or_else(|_| unreachable!("the cancelled reservation has no remaining owners"))
                .into_inner();
            let _ = profile.rollback_unreleased_start(session.into_durable()).await;
        }
        return Step::Done(registry::failure(
            Action::Start,
            StructuredErrorCode::Cancelled,
            Some(session_id),
        ));
    }

    let drive_session = working_handle.clone();
    let session_driver = registry.seams.session_driver;
    let owner_handle = guard.native_owner_handle();
    if let Some(handle) = &owner_handle {
        session_driver.own_terminal(&session_id, Arc::clone(handle));
    }
    let driven_session_id = session_id.clone();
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
        if let Some(handle) = &owner_handle {
            session_driver.release_terminal(&driven_session_id, handle);
        }
    });
    session_driver.drive(drive_future);

    drop(guard);
    let wait_started = clock.elapsed();
    Step::Pending(Pending::Start(PendingStart {
        reservation_index: reservation.index,
        session_id,
        persistence,
        working_handle,
        poll: PollState {
            clock,
            timer,
            condition,
            ceiling,
            wait_started,
        },
    }))
}

/// Finishes a [`begin_start`] once its poll is done, under the registry lock
/// again.
pub(crate) async fn finish_start<'host>(
    registry: &mut SupportedRegistry<'host>,
    profile: &mut ProfileStore,
    lineage: &'host dyn ProcessLineage,
    processes: &'host dyn BackgroundProcesses,
    pending: PendingStart<'host>,
    polled: Result<ReturnOutcome, SessionLost>,
) -> ActionOutcome {
    let PendingStart {
        reservation_index,
        session_id,
        persistence,
        working_handle,
        poll,
    } = pending;
    let timer = poll.timer;
    let tmux = registry.seams.tmux;

    let mut guard = working_handle.lock().await;
    let outcome = match polled {
        Ok(outcome) => outcome,
        Err(_session_lost) => {
            let code = guard.start_failure_code();
            guard.end_failed_start().await;
            drop(guard);
            registry.release_reference(reservation_index, &working_handle);
            return registry::failure(Action::Start, code, Some(session_id));
        }
    };
    if outcome == ReturnOutcome::Cancelled {
        guard.abort_start(lineage, processes, tmux).await;
        drop(guard);
        registry.remove_owned(reservation_index, &working_handle, timer).await;
        profile.unregister_resident(&session_id);
        return registry::failure(Action::Start, StructuredErrorCode::Cancelled, Some(session_id));
    }
    if return_outcome_is_terminal(&outcome) {
        guard.finalize_backend();
    }
    let authorization = Authorization {
        actor: persistence.grant().actor(),
        controls: persistence.grant().controls(),
    };
    let result = guard.start_result(outcome, &authorization);
    drop(guard);
    registry.release_reference(reservation_index, &working_handle);
    ActionOutcome::Success(ActionResult::Start(Box::new(result)))
}

/// Writes to a session, or moves its write lease, if its request's claim is
/// authorized to.
///
/// As with [`read`], the resident case is taken as `resident_write`, since the whole of it
/// already lives in `execute.rs` around [`Session::write_action`].
///
/// Only [`WriteIntent::Release`] has a non-resident arm: giving the lease
/// back is a change to the record, which a session nobody holds still has,
/// where typing into one needs a terminal that is no longer there. It
/// accepts no bytes, so its result reports none.
#[expect(
    clippy::too_many_arguments,
    reason = "Explicit host seams preserve ownership boundaries at the call site."
)]
pub(crate) async fn write<F, Fut, E>(
    registry: &mut SupportedRegistry<'_>,
    profile: &mut ProfileStore,
    request: &WriteRequest,
    catalog: &dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    cancel: &CancelToken,
    now: UnixMillis,
    resident_write: F,
) -> ActionOutcome
where
    F: FnOnce(SessionHandle) -> Fut,
    Fut: Future<Output = Result<ActionResult, E>>,
    E: ActionFaultCode,
{
    if let Some(reference) = registry.find(&request.session_id).await {
        let outcome = match resident_write(Rc::clone(&reference.session)).await {
            Ok(result) => ActionOutcome::Success(result),
            Err(error) => action_error(Action::Write, request.session_id.clone(), &error),
        };
        registry.release_reference(reference.index, &reference.session);
        return outcome;
    }

    if request.intent != WriteIntent::Release {
        return registry::failure(
            Action::Write,
            StructuredErrorCode::SessionNotFound,
            Some(request.session_id.clone()),
        );
    }
    if cancel.is_cancelled() {
        return registry::failure(
            Action::Write,
            StructuredErrorCode::Cancelled,
            Some(request.session_id.clone()),
        );
    }
    let Ok(handle) = profile.open_terminal(&request.session_id).await else {
        return registry::failure(
            Action::Write,
            StructuredErrorCode::SessionNotFound,
            Some(request.session_id.clone()),
        );
    };
    let Some(claim) = request.authority.as_ref() else {
        profile.release_terminal(&request.session_id);
        return registry::failure(
            Action::Write,
            StructuredErrorCode::AuthorityDenied,
            Some(request.session_id.clone()),
        );
    };

    let outcome = {
        let mut guard = handle.lock().await;
        match guard
            .durable_mut()
            .release_write_lease(claim, catalog, processes, now)
            .await
        {
            Ok(authorization) => {
                #[expect(clippy::expect_used, reason = "no accepted bytes is never more than a write carries")]
                let result = WriteResult::new(projected_facts(guard.durable().facts(), &authorization), 0)
                    .expect("no accepted bytes is never more than a write carries");
                ActionOutcome::Success(ActionResult::Write(Box::new(result)))
            }
            Err(error) => action_error(Action::Write, request.session_id.clone(), &error),
        }
    };
    profile.release_terminal(&request.session_id);
    outcome
}

/// Waits for a resident session to reach `request.return_when`, or for
/// `request.safety_ceiling_ms` to run out first.
///
/// Unlike [`read`]/[`screen`]/[`close`]/[`cancel_authorized`], this needs no resident-path
/// callback: it uses [`Session::durable_mut`], [`Session::wait_for`] and
/// [`Session::wait_result`] directly.
///
/// A session that is not in the table has nothing left to wait on, so the
/// non-resident arm answers only [`ReturnCondition::Exit`], and only from the
/// termination its record already wrote down
/// ([`DurableSession::termination_outcome`]): every other condition, and a
/// record with no termination at all, is as far out of reach as a session
/// that was never opened, and reports the same not-found.
#[expect(
    clippy::too_many_arguments,
    reason = "Explicit host seams preserve ownership boundaries at the call site."
)]
pub(crate) async fn begin_wait<'host>(
    registry: &mut SupportedRegistry<'host>,
    profile: &mut ProfileStore,
    request: &WaitRequest,
    clock: &'host dyn Clock,
    timer: &'host dyn Timer,
    _cancel: &CancelToken,
    catalog: &dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> Step<Pending<'host>> {
    let Some(reference) = registry.find(&request.session_id).await else {
        return Step::Done(wait_on_a_terminated_record(profile, request, catalog, processes, now).await);
    };
    let Some(claim) = request.authority.as_ref() else {
        registry.release_reference(reference.index, &reference.session);
        return Step::Done(registry::failure(
            Action::Wait,
            StructuredErrorCode::AuthorityDenied,
            Some(request.session_id.clone()),
        ));
    };

    let mut guard = reference.session.lock().await;
    let authorization = match guard.durable_mut().begin_wait(claim, catalog, processes, now).await {
        Ok(authorization) => authorization,
        Err(error) => {
            drop(guard);
            let outcome = action_error(Action::Wait, request.session_id.clone(), &error);
            registry.release_reference(reference.index, &reference.session);
            return Step::Done(outcome);
        }
    };

    drop(guard);
    let ceiling = Duration::from_millis(request.safety_ceiling_ms.get());
    let wait_started = clock.elapsed();
    Step::Pending(Pending::Wait(PendingWait {
        reference,
        session_id: request.session_id.clone(),
        authorization,
        poll: PollState {
            clock,
            timer,
            condition: request.return_when.clone(),
            ceiling,
            wait_started,
        },
    }))
}

/// Finishes a [`begin_wait`] once its poll is done, under the registry lock
/// again.
pub(crate) async fn finish_wait(
    registry: &mut SupportedRegistry<'_>,
    pending: PendingWait<'_>,
    polled: Result<ReturnOutcome, SessionLost>,
) -> ActionOutcome {
    let PendingWait {
        reference,
        session_id,
        authorization,
        poll,
    } = pending;
    let now = UnixMillis::from_system_time(poll.clock.now()).unwrap_or(UnixMillis::new(0));

    let mut guard = reference.session.lock().await;
    let outcome = match polled {
        Ok(outcome) => outcome,
        Err(_session_lost) => {
            let _ = guard.durable_mut().finish_wait(authorization.actor, false, now).await;
            guard.finalize_backend();
            drop(guard);
            registry.release_reference(reference.index, &reference.session);
            return registry::failure(Action::Wait, StructuredErrorCode::SessionLost, Some(session_id));
        }
    };

    if return_outcome_is_terminal(&outcome) {
        guard.finalize_backend();
    }

    let final_outcome = match guard
        .durable_mut()
        .finish_wait(authorization.actor, outcome == ReturnOutcome::Cancelled, now)
        .await
    {
        Ok(()) => {
            let result = guard.wait_result(outcome, &authorization);
            ActionOutcome::Success(ActionResult::Wait(Box::new(result)))
        }
        Err(error) => action_error(Action::Wait, session_id, &error),
    };
    drop(guard);
    registry.release_reference(reference.index, &reference.session);
    final_outcome
}

/// Test-only convenience: runs [`begin_start`] through to [`finish_start`],
/// polling in between the way [`TerminalBackend::execute`]'s default body
/// does. Existing tests assert on a single [`ActionOutcome`], not on the
/// split steps the production host now drives one at a time.
#[cfg(test)]
async fn start<'host>(
    registry: &mut SupportedRegistry<'host>,
    profile: &mut ProfileStore,
    request: &StartRequest,
    lineage: &'host dyn ProcessLineage,
    processes: &'host dyn BackgroundProcesses,
    cancel: &CancelToken,
    now: UnixMillis,
) -> ActionOutcome {
    let timer = registry.seams.timer;
    match begin_start(registry, profile, request, lineage, processes, cancel, now).await {
        Step::Done(outcome) => outcome,
        Step::Pending(mut pending) => {
            let polled = loop {
                match pending.poll(cancel).await {
                    PollStep::Done(polled) => break polled,
                    PollStep::Continue => timer.sleep(Duration::from_millis(5)).await,
                }
            };
            let Pending::Start(started) = pending else {
                unreachable!("begin_start only ever returns a Pending::Start")
            };
            let Polled::Return(polled) = polled else {
                unreachable!("start outcome")
            };
            finish_start(registry, profile, lineage, processes, started, polled).await
        }
    }
}

/// Test-only convenience: runs [`begin_wait`] through to [`finish_wait`], the
/// same way [`start`] above does for a start.
#[cfg(test)]
#[expect(clippy::too_many_arguments, reason = "mirrors begin_wait's own parameter list")]
async fn wait<'host>(
    registry: &mut SupportedRegistry<'host>,
    profile: &mut ProfileStore,
    request: &WaitRequest,
    clock: &'host dyn Clock,
    timer: &'host dyn Timer,
    cancel: &CancelToken,
    catalog: &dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> ActionOutcome {
    match begin_wait(
        registry, profile, request, clock, timer, cancel, catalog, processes, now,
    )
    .await
    {
        Step::Done(outcome) => outcome,
        Step::Pending(mut pending) => {
            let polled = loop {
                match pending.poll(cancel).await {
                    PollStep::Done(polled) => break polled,
                    PollStep::Continue => timer.sleep(Duration::from_millis(5)).await,
                }
            };
            let Pending::Wait(waited) = pending else {
                unreachable!("begin_wait only ever returns a Pending::Wait")
            };
            let Polled::Return(polled) = polled else {
                unreachable!("wait outcome")
            };
            finish_wait(registry, waited, polled).await
        }
    }
}

/// Answers a wait for a session nobody holds, from the termination its record
/// already wrote down.
async fn wait_on_a_terminated_record(
    profile: &mut ProfileStore,
    request: &WaitRequest,
    catalog: &dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> ActionOutcome {
    let not_found = || {
        registry::failure(
            Action::Wait,
            StructuredErrorCode::SessionNotFound,
            Some(request.session_id.clone()),
        )
    };
    if request.return_when != ReturnCondition::Exit {
        return not_found();
    }
    let Ok(handle) = profile.open_terminal(&request.session_id).await else {
        return not_found();
    };
    let Some(claim) = request.authority.as_ref() else {
        profile.release_terminal(&request.session_id);
        return registry::failure(
            Action::Wait,
            StructuredErrorCode::AuthorityDenied,
            Some(request.session_id.clone()),
        );
    };

    let outcome = {
        let mut guard = handle.lock().await;
        match guard
            .durable_mut()
            .authorize(claim, Action::Wait, catalog, processes, now)
            .await
        {
            Ok(authorization) => match guard.durable().termination_outcome() {
                Some(outcome) => ActionOutcome::Success(ActionResult::Wait(Box::new(WaitResult {
                    session: projected_facts(guard.durable().facts(), &authorization),
                    outcome,
                }))),
                None => not_found(),
            },
            Err(error) => action_error(Action::Wait, request.session_id.clone(), &error),
        }
    };
    profile.release_terminal(&request.session_id);
    outcome
}

/// Runs `operation` against a resident session, or reports it not found.
///
/// The caller supplies `operation` so it runs against the session held by the registry.
pub(crate) async fn with_session<F, Fut, E>(
    registry: &mut SupportedRegistry<'_>,
    action: Action,
    session_id: &SessionId,
    operation: F,
) -> ActionOutcome
where
    F: FnOnce(SessionHandle) -> Fut,
    Fut: Future<Output = Result<ActionResult, E>>,
    E: ActionFaultCode,
{
    let Some(reference) = registry.find(session_id).await else {
        return registry::failure(action, StructuredErrorCode::SessionNotFound, Some(session_id.clone()));
    };
    let outcome = match operation(Rc::clone(&reference.session)).await {
        Ok(result) => ActionOutcome::Success(result),
        Err(error) => action_error(action, session_id.clone(), &error),
    };
    registry.release_reference(reference.index, &reference.session);
    outcome
}

pub(crate) async fn deinit(
    registry: &mut SupportedRegistry<'_>,
    lineage: &dyn ProcessLineage,
    processes: &dyn BackgroundProcesses,
    tmux: &TmuxBackendSeams<'_>,
) {
    let sessions = registry.drain();
    for session in &sessions {
        session.lock().await.shutdown(lineage, processes).await;
    }
    for session in sessions {
        session.lock().await.deinit(lineage, processes, tmux).await;
    }
}

/// The same reasoning [`deinit`]'s doc comment gives for `self.alloc.destroy`, `self.recovery`,
/// and `self.* = undefined` applies here unchanged.
pub(crate) async fn deinit_recovery_attempt(registry: &mut SupportedRegistry<'_>, tmux: &TmuxBackendSeams<'_>) {
    for session in registry.drain() {
        session.lock().await.deinit_recovered_registry_attempt(tmux).await;
    }
}

/// Why [`init`] could not bring the registry up.
///
/// Only one variant may carry `#[from] StoreError`, since `thiserror`
/// generates one `From<StoreError>` impl per `#[from]` field; the second
/// site that raises `StoreError` (`CloseCleanupPending`) is instead
/// constructed explicitly.
#[derive(Debug, thiserror::Error)]
#[allow(missing_docs)]
pub enum InitRegistryError {
    /// `ProfileStore::recover` failed.
    #[error(transparent)]
    Recover(#[from] RecoverError),
}

/// Why [`init`] left one recovered session for the next startup to retry.
/// Each becomes a recovery diagnostic for that session alone.
#[derive(Debug, thiserror::Error)]
enum RecoveredSessionError {
    /// The session's pending close transaction could not be read.
    #[error("a recovered session's pending close transaction could not be read: {0}")]
    CloseCleanupPending(#[source] StoreError),
    /// [`finalize_recovered_close_backend`] failed.
    #[error(transparent)]
    CloseBackend(#[from] FinalizeRecoveredCloseBackendError),
    /// The session's pending close transaction could not be finished.
    #[error("a recovered session's pending close transaction could not be finished: {0}")]
    FinishClose(#[source] StoreError),
    /// [`recover_tmux::recover_tmux`] failed on a session handed off to it.
    #[error(transparent)]
    RecoverTmux(#[from] recover_tmux::RecoverTmuxAttemptError),
}

/// `lineage` exists only to hand to
/// [`recover_tmux::recover_tmux`] for the tmux-handoff branch below, the
/// same reason [`start`] already takes `lineage` as an ordinary per-call
/// parameter rather than something [`super::registry::RegistrySeams`]
/// carries.
///
/// A recovered session whose pending close cannot be finished, or whose
/// tmux adoption fails, becomes that session's diagnostic in
/// `registry.recovery` and keeps its durable close transaction for the next
/// startup or listing to retry; every other session still recovers.
///
/// # Errors
///
/// [`InitRegistryError`] only when the profile's sessions directory cannot
/// be listed at all.
pub(crate) async fn init<'host>(
    registry: &mut SupportedRegistry<'host>,
    profile: &mut ProfileStore,
    lineage: &'host dyn ProcessLineage,
    processes: &dyn BackgroundProcesses,
    now: UnixMillis,
) -> Result<(), InitRegistryError> {
    let host_identity = registry.seams.host_identity.clone();
    let durable_root = registry.seams.durable_root.clone();
    let transport_root = registry.seams.transport_root.clone();
    let mut recovered = profile
        .recover(&host_identity, now, processes)
        .await
        .map_err(InitRegistryError::Recover)?;

    let tmux = registry.seams.tmux;
    let namespace_seams = namespace_seams(tmux);
    for mut durable in std::mem::take(&mut recovered.sessions) {
        let owner_id = durable.record().owner_session_id.clone();
        let terminal_id = durable.record().session_id.clone();
        let outcome = recover_session(
            registry,
            &namespace_seams,
            &durable_root,
            &transport_root,
            &mut durable,
            now,
        )
        .await;
        let outcome = match outcome {
            Ok(SessionRecovery::Settled) => Ok(()),
            Ok(SessionRecovery::AdoptTmux) => recover_tmux::recover_tmux(registry, profile, durable, lineage, now)
                .await
                .map_err(RecoveredSessionError::from),
            Err(error) => Err(error),
        };
        if let Err(error) = outcome {
            recovered.append_diagnostic(&owner_id, &terminal_id, error.to_string());
        }
    }

    registry.recovery = recovered;
    Ok(())
}

/// What [`init`] still has to do with one recovered session once its
/// pending close, if any, is finished.
enum SessionRecovery {
    Settled,
    AdoptTmux,
}

async fn recover_session(
    registry: &SupportedRegistry<'_>,
    namespace_seams: &NamespaceSeams<'_>,
    durable_root: &str,
    transport_root: &str,
    durable: &mut DurableSession,
    now: UnixMillis,
) -> Result<SessionRecovery, RecoveredSessionError> {
    if durable
        .close_cleanup_pending()
        .await
        .map_err(RecoveredSessionError::CloseCleanupPending)?
    {
        finalize_recovered_close_backend(namespace_seams, durable_root, transport_root, durable.record()).await?;
        durable
            .finish_close(now)
            .await
            .map_err(RecoveredSessionError::FinishClose)?;
    }
    let record = durable.record();
    if record.backend != Backend::Tmux {
        return Ok(SessionRecovery::Settled);
    }
    if matches!(record.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
        return Ok(SessionRecovery::AdoptTmux);
    }
    cleanup_owned_namespace(
        registry.seams.tmux,
        durable_root,
        transport_root,
        &record.backend_identity,
    )
    .await;
    Ok(SessionRecovery::Settled)
}

/// The supported native registry, as [`crate::host::run`] sees it.
///
/// [`SupportedRegistry`] itself owns only the session table and the [`registry::RegistrySeams`]
/// `start`/`recoverTmux`/drive need; every other dispatch function in this file
/// (`cancel_authorized`, [`execute::begin_authorized`]) needs a [`ProfileStore`] and several
/// more seams (`catalog`, `processes`, `lineage`, `workspace_root`, `cwd`) as ordinary sibling
/// parameters alongside `registry`, because [`Registry::cancel_authorized`] and
/// [`TerminalBackend::begin_authorized`] have fixed, narrow `&mut self` signatures with no
/// per-call channel for any of it.
///
/// Neither free function changes: [`Registry::cancel_authorized`] below
/// delegates to [`cancel_authorized`], [`TerminalBackend::begin_authorized`]
/// delegates to [`execute::begin_authorized`], and this only supplies, from
/// its own fields, the parameters beyond `registry`/`profile` each one needs.
pub struct SupportedHostRegistry<'host> {
    registry: SupportedRegistry<'host>,
    profile: ProfileStore,
    catalog: &'host dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &'host dyn BackgroundProcesses,
    lineage: &'host dyn ProcessLineage,
}

impl<'host> SupportedHostRegistry<'host> {
    /// Builds a session table from the host seams and recovers retained sessions before
    /// returning.
    pub async fn new(
        seams: registry::RegistrySeams<'host>,
        mut profile: ProfileStore,
        catalog: &'host dyn crate::store::durable_session::OwnerCatalogVerifier,
        processes: &'host dyn BackgroundProcesses,
        lineage: &'host dyn ProcessLineage,
        now: UnixMillis,
    ) -> Result<Self, InitRegistryError> {
        let mut registry = SupportedRegistry::for_seams(seams);
        init(&mut registry, &mut profile, lineage, processes, now).await?;
        Ok(Self {
            registry,
            profile,
            catalog,
            processes,
            lineage,
        })
    }
}

/// Trait plumbing only: [`execute::begin_authorized`] never itself fails
/// (see its own doc comment), so [`TerminalBackend::begin_authorized`]
/// below never actually constructs this. The sole variant exists to satisfy
/// [`TerminalBackend::Error`]'s `From<MissingTerminalAuthorityError>` bound, which
/// backs [`TerminalBackend::execute`]'s default body
/// (`request.shows_authority()?`) for any caller that reaches
/// [`SupportedHostRegistry`] through that default rather than calling
/// `begin_authorized` directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[allow(missing_docs)]
pub enum SupportedHostRegistryError {
    #[error(transparent)]
    MissingAuthority(#[from] MissingTerminalAuthorityError),
}

#[async_trait(?Send)]
impl<'host> Registry for SupportedHostRegistry<'host> {
    type CancelError = CancelAuthorizedError;

    async fn shutdown(&mut self, _deadline: crate::host::ShutdownDeadline) {
        let clock = self.registry.seams.clock;
        let tmux = self.registry.seams.tmux;
        for session in self.registry.drain() {
            let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
            session.lock().await.finish_owner_shutdown(now, tmux).await;
        }
    }

    async fn begin_owner_departure(&mut self, session_id: &SessionId) -> bool {
        let Some(reference) = self.registry.find(session_id).await else {
            return false;
        };
        let now = UnixMillis::from_system_time(self.registry.seams.clock.now()).unwrap_or(UnixMillis::new(0));
        let native = reference.session.lock().await.begin_owner_departure(now).await;
        self.registry.release_reference(reference.index, &reference.session);
        native
    }

    async fn finish_owner_departure(&mut self, session_id: &SessionId) {
        let Some(reference) = self.registry.find(session_id).await else {
            return;
        };
        reference.session.lock().await.finish_owner_departure();
        self.registry.release_reference(reference.index, &reference.session);
    }

    /// Delegates to the free function [`cancel_authorized`], supplying
    /// `catalog`/`processes`/`now` from this struct's own fields and a
    /// resident closure built the same way [`execute::begin_authorized`]
    /// builds one for `read`/`screen`/`close`: lock the resident
    /// [`Session`], reach its [`crate::store::durable_session::DurableSession`]
    /// through [`ResidentDurable::durable_mut`], and cancel the claim there.
    async fn cancel_authorized(
        &mut self,
        session_id: &SessionId,
        claim: &AuthorityClaim,
    ) -> Result<(), Self::CancelError> {
        let now = UnixMillis::from_system_time(self.registry.seams.clock.now()).unwrap_or(UnixMillis::new(0));
        let catalog = self.catalog;
        let processes = self.processes;
        cancel_authorized(
            &mut self.registry,
            &mut self.profile,
            session_id,
            claim,
            catalog,
            processes,
            now,
            move |handle| async move {
                handle
                    .lock()
                    .await
                    .durable_mut()
                    .cancel_claim(claim, catalog, processes, now)
                    .await
            },
        )
        .await
    }
}

#[async_trait(?Send)]
impl<'host> TerminalBackend for SupportedHostRegistry<'host> {
    type Error = SupportedHostRegistryError;
    type Pending = Pending<'host>;
    type Polled = Polled;

    /// Delegates to [`execute::begin_authorized`], which never itself
    /// fails, supplying every seam that function needs beyond
    /// `registry`/`profile` from this struct's own fields.
    async fn begin_authorized(
        &mut self,
        request: &ActionRequest,
        cancelled: &CancelToken,
    ) -> Result<Step<Self::Pending>, Self::Error> {
        let clock = self.registry.seams.clock;
        let timer = self.registry.seams.timer;
        let tmux_seams = self.registry.seams.tmux;
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));

        Ok(execute::begin_authorized(
            &mut self.registry,
            &mut self.profile,
            request.clone(),
            self.catalog,
            self.processes,
            self.lineage,
            clock,
            timer,
            cancelled,
            tmux_seams,
            now,
        )
        .await)
    }

    /// Pending actions retain their own resident reference, never registry access.
    /// Close also releases session access while waiting for backend events.
    async fn poll_pending(pending: &mut Self::Pending, cancelled: &CancelToken) -> PollStep<Self::Polled> {
        pending.poll(cancelled).await
    }

    async fn finish_authorized(
        &mut self,
        pending: Self::Pending,
        polled: Self::Polled,
    ) -> Result<ActionOutcome, Self::Error> {
        Ok(match (pending, polled) {
            (Pending::Start(pending), Polled::Return(polled)) => {
                finish_start(
                    &mut self.registry,
                    &mut self.profile,
                    self.lineage,
                    self.processes,
                    pending,
                    polled,
                )
                .await
            }
            (Pending::Wait(pending), Polled::Return(polled)) => finish_wait(&mut self.registry, pending, polled).await,
            (Pending::Close(_pending), Polled::Close(outcome)) => outcome,
            _ => unreachable!("the pending action is finished with its own polled outcome"),
        })
    }
}

mod execute;
mod inspect;
mod recover_tmux;

#[cfg(test)]
mod owner_recovery_tests;

#[cfg(test)]
mod start_tests;

#[cfg(test)]
mod tmux_launch_fixture;

#[cfg(test)]
pub(crate) async fn close_test_registry<'host>(
    session: SessionHandle,
    seams: registry::RegistrySeams<'host>,
    catalog: &'host dyn crate::store::durable_session::OwnerCatalogVerifier,
    processes: &'host dyn BackgroundProcesses,
    lineage: &'host dyn ProcessLineage,
) -> SupportedHostRegistry<'host> {
    let home = MemoryPrivateDir::new();
    let roots = MemoryPrivateRoots::new().with_root(
        "/home/p",
        home as std::sync::Arc<dyn trogonai_harness_host::PrivateDirHandle>,
    );
    let profile = ProfileStore::open(
        &roots,
        std::path::Path::new("/home/p"),
        crate::store::Options::default(),
    )
    .await
    .expect("memory profile");
    let mut registry = SupportedRegistry::for_seams(seams);
    registry.reserve(session).await.expect("resident reservation");
    SupportedHostRegistry {
        registry,
        profile,
        catalog,
        processes,
        lineage,
    }
}

#[cfg(test)]
mod tests;
