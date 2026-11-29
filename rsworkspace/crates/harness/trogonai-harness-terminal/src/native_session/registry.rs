//! The native backend used on a host that cannot run terminals at all, and
//! the session table and its bookkeeping that `SupportedRegistry` needs
//! before it can dispatch a single action.
//!
//! **The session-ownership handle decision** that used to block every one of
//! these is settled: a resident session is held as
//! `Rc<futures_util::lock::Mutex<super::session::Session>>` (precedented at
//! `crates/core/acp/trogonai_harness_acp/src/active_session.rs`). `SupportedRegistry`
//! below carries the `sessions`/`references`/`recycle_cursor` fields that
//! decision unblocks, plus `recovery`, added once [`super::supported_registry`]'s
//! `init` needed somewhere to leave what recovery produced. `alloc` has no
//! Rust equivalent; `tracker`, `host_identity`, `durable_root`, and
//! `transport_root` are carried on [`RegistrySeams`] instead of directly on
//! this struct, since they are read-only host dependencies rather than
//! registry state; `profile` is never a stored field at all, reaching every
//! method (`init` included) as a per-call parameter, the same as `start`'s
//! own `profile` parameter.
//!
//! **`reserve`, `find`, `removeOwned` and `releaseReference` are now
//! tested** against real `Rc<Mutex<super::session::Session>>` values built
//! through [`super::session::Session::for_tests`], the `pub(crate)`,
//! `#[cfg(test)]` test-construction helper `session.rs` grew for exactly
//! this: nothing outside that module can otherwise construct a `Session`.
//! `for_tests` only lets a caller choose the session id, the lifecycle and
//! the `live_counted` flag, which is all this file's slot assignment,
//! eviction and reference counting ever reads off a candidate (through
//! [`super::session::Session::is_recyclable`] and
//! [`super::session::Session::session_id`]); every other field is a
//! sensible default. `removeOwned`'s retry branch cannot be driven to
//! completion in a single-threaded test, for the same reason the loop above
//! is kept rather than simplified: nothing outside the registry can mutate
//! it while it holds `&mut self` across a wait. Those tests instead prove
//! the branch was entered and is genuinely waiting, using a timer that
//! records the call and then never resolves, polled once with
//! `now_or_never`.
//!
//! This file was store-2-2's and is handed to native-ledger-2 as of
//! team-lead's most recent assignment; the bullets below are corrected to
//! that ownership and to what has since landed elsewhere, in place of an
//! earlier version of this doc that had gone stale on both counts.
//!
//! Every other name is still blocked:
//!
//! # What `start`/`recoverTmux` still need beyond the resident-handle ruling
//!
//! Team-lead's `ResidentDurable` ruling settles who owns a resident
//! `Session` and how `ProfileStore` reaches its `DurableSession` without
//! cloning it. It does not settle a second, larger question this pass's own
//! reading of `session.rs` surfaced: where `SupportedRegistry` gets the
//! rest of what `Session::init`, `Session::recover_tmux` and
//! `Session::drive` need to run at all.
//!
//! `Session::init` (session.rs:842) takes twelve parameters, five with no
//! reference-side counterpart on `SupportedRegistry`'s own fields:
//! `capability: SessionChildCapability`, `configured_login_shell: Option<&Path>`,
//! `target_os: TargetOs`, `options: Options`, `entropy: &dyn Entropy` and
//! `profile: &dyn ProfileCapacity`. `Session::recover_tmux` takes a
//! `RecoverTmuxSeams<'a>` (session.rs:787), bundling `control`, `injection`,
//! `timer`, `clock`, `files`, `resolver`, `workspace_root`, `cwd` and more;
//! `Session::drive` takes an analogous `DriveSeams<'a, 'm>` (session.rs:296).
//! Grepping the whole crate finds no production caller of `Session::init`
//! anywhere: its only four callers are `session.rs`'s own `#[cfg(test)]`
//! module, so nobody has yet decided where any of this comes from at the
//! dispatch level.
//!
//! [`crate::operation::TerminalBackend::begin_authorized`] is the only
//! channel from `host.rs` into whichever backend it dispatches to, and its
//! signature is `(&mut self, request: &ActionRequest, cancelled:
//! &CancelToken)`: no per-call room for any of the above. That makes this
//! struct's own fields the only place these seams could live, set once at
//! construction, the same way `HostRuntime` (`host.rs:1183`) bundles
//! `clock`/`timer`/`entropy`/`files`/`process_lineage`/`process_provider`
//! for `host.rs`'s own accept loop. Nothing today wires `HostRuntime` (or
//! anything else) into constructing a `SupportedRegistry`/`UnsupportedRegistry`
//! with real seams; grepping `host.rs` for `Registry::new`/`Registry {`
//! finds no production construction site at all yet, only doc-comment
//! mentions. `deinit`/`deinitRecoveryAttempt` avoid this question entirely,
//! since neither dispatches through `TerminalBackend` and each takes its
//! own seams as ordinary per-call parameters instead (see the
//! `deinit`/`deinitRecoveryAttempt` bullet above).
//!
//! This is reported to team-lead as its own question, the same way the
//! resident-handle question was: which of `SupportedRegistry`'s own fields
//! carry `entropy`, `profile: &dyn ProfileCapacity`,
//! `configured_login_shell`, `target_os`, `options` and the
//! `RecoverTmuxSeams`/`DriveSeams` field lists, and where at construction
//! time (`HostRuntime`, a narrower bundle, or something else) they come
//! from. `start` and `recoverTmux` stay undefined pending that ruling
//! rather than guessing at a shape team-lead has not reviewed.

use std::path::Path;
use std::rc::Rc;
#[cfg(test)]
use std::time::Duration;

use async_trait::async_trait;
use futures_util::lock::Mutex;

use crate::lifecycle::Action;
use crate::operation::{MissingTerminalAuthorityError, PollStep, Step, TerminalBackend};
use crate::request::ActionRequest;
use crate::result::{ActionOutcome, StructuredError, StructuredErrorCode};
use crate::shell::Backend;
use crate::store::Record;
use crate::store::durable_session::{CloseCommitOutcome, ProfileCapacity, StoreError};
use crate::store::options::Options;
use crate::store::owner_identity::OwnerIdentity;
use crate::store::profile_store::RecoveredList;
use crate::tmux_session::{
    AuthenticatedProcessIdentity, BackendSeams as TmuxBackendSeams, CleanupOwnedNamespaceCheckedError, NamespaceSeams,
    cleanup_owned_namespace_checked,
};
use trogonai_harness_host::background_process::{BackgroundProcessError, BackgroundProcesses};
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::Timer;
use trogonai_harness_host::{
    Clock, Entropy, Environment, FileSystem, PrivateRoots, RunningExecutable, TerminalSessions,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_session::child_store::Mode as CapabilityMode;
use trogonai_harness_types::process_token::TokenMatch;
use trogonai_harness_types::{ProcessInstanceToken, SessionId};
use trogonai_harness_workspace::PathResolver;

use super::session::Session;
use super::session_driver::SessionDriver;
use super::work_tracker::WorkTracker;

/// Every refusal `SupportedRegistry` reports is built through this.
pub(crate) fn failure(action: Action, code: StructuredErrorCode, session_id: Option<SessionId>) -> ActionOutcome {
    ActionOutcome::Failure(StructuredError {
        action,
        code,
        session_id,
        retryable: false,
    })
}

#[cfg(test)]
use super::session_driver::tests::RecordingDriver;
use crate::native_session::constants::{MAX_SESSIONS, WAIT_POLL};
#[cfg(test)]
use std::sync::Arc;
#[cfg(test)]
use trogonai_harness_host::background_process::UnavailableProcesses;
#[cfg(test)]
use trogonai_harness_host::env::NoEnvironment;
#[cfg(test)]
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedExecutable, FixedTimer, MemoryFileSystem, ScriptedTerminalSessions,
};
#[cfg(test)]
use trogonai_harness_host::private_file::NoPrivateFiles;
#[cfg(test)]
use trogonai_harness_host::private_listener::NoPrivateListeners;
#[cfg(test)]
use trogonai_harness_host::private_root::NoPrivateRoots;
#[cfg(test)]
use trogonai_harness_host::trace::Tracer;

/// A resident session, shared between the registry's table and whatever
/// `SessionReference` or background task also holds it.
type SessionHandle = Rc<Mutex<Session>>;

pub(crate) struct Reservation {
    /// Which slot the session was placed in.
    pub(crate) index: usize,
    /// The session recycled to make room for it, if the table was full.
    pub(crate) evicted: Option<SessionHandle>,
}

pub(crate) struct SessionReference {
    /// Which slot this session sits in.
    pub(crate) index: usize,
    /// The session itself, with one more reader now counted against it.
    pub(crate) session: SessionHandle,
}

/// A counted resident reference that can outlive registry access.
pub(crate) struct OwnedSessionReference {
    pub(crate) session: SessionHandle,
    count: Rc<std::cell::Cell<usize>>,
}

impl Drop for OwnedSessionReference {
    fn drop(&mut self) {
        self.count.set(self.count.get() - 1);
    }
}

/// Every host dependency `Session::init`, `Session::recover_tmux`, and
/// `Session::drive` need beyond the per-call request data `start`,
/// `recoverTmux`, and the drive path already receive as arguments.
///
/// Mirrors [`crate::host::HostRuntime`]'s own shape: a borrowed `&'host dyn`
/// for every seam the host owns and outlives the registry, an owned value
/// for plain data the registry is free to copy or clone. Sized to what
/// [`super::supported_registry`]'s `start` needs, now that `start` is a
/// caller of [`super::session::Session::drive`]: `environment` and
/// `session_driver` were added for exactly that call, the same reasoning
/// that put every other field here. `lineage` and `processes` stay off this
/// struct: both are already `start`'s own per-call parameters, needed only
/// by the launch-failure teardown path.
///
/// **Deviation from the literal field list first proposed for this
/// struct**: rather than a stored `capability: SessionChildCapability`,
/// this carries `roots` and `capability_mode` instead. `SessionChildCapability`
/// (`trogonai_harness_session::child_store`) is scoped to one session's own private
/// directory and holds that session's mutable state; storing a single
/// instance on the registry and handing it to every session `start` creates
/// would be wrong; each session must get its own, built fresh from `roots`
/// and `durable_root` at the point `start` creates it. Reported to
/// team-lead as open to override.
#[allow(missing_docs)]
pub struct RegistrySeams<'host> {
    /// Where each session's own private capability directory is opened
    /// from, under [`Self::durable_root`].
    pub roots: &'host dyn PrivateRoots,
    /// The mode a freshly built `SessionChildCapability` opens under.
    pub capability_mode: CapabilityMode,
    /// The login shell path configured for this host, if any.
    pub configured_login_shell: Option<&'host Path>,
    pub target_os: TargetOs,
    pub options: Options,
    pub entropy: &'host dyn Entropy,
    pub clock: &'host dyn Clock,
    pub timer: &'host dyn Timer,
    pub profile_capacity: &'host dyn ProfileCapacity,
    pub files: &'host dyn FileSystem,
    pub resolver: &'host PathResolver,
    pub running_executable: &'host dyn RunningExecutable,
    pub terminal_sessions: &'host dyn TerminalSessions,
    pub tmux: &'host TmuxBackendSeams<'host>,
    pub host_identity: OwnerIdentity,
    /// The root under which each session's own private durable directory is
    /// filed, named `<durable_root>/<session id>`.
    pub durable_root: String,
    pub transport_root: String,
    /// The one [`WorkTracker`] every session `start` creates reports to.
    ///
    /// `Session::init` takes its tracker as an owned `Box<dyn WorkTracker>`, which an `Rc`
    /// cannot be coerced into without also giving `Session` shared ownership of the registry's
    /// own tracker value; [`SharedWorkTracker`] is the named adapter that closes that gap,
    /// wrapping a clone of this `Rc` behind a fresh `Box` per session without changing
    /// `Session::init`'s signature.
    pub tracker: Rc<dyn WorkTracker>,
    /// Reads the test-only delay hooks a driven tmux control sub-future
    /// reads, forwarded to [`super::session::DriveSeams::environment`].
    pub environment: &'host dyn Environment,
    /// Where `start` (and, once wired, `recoverTmux`) hands off
    /// [`super::session::Session::drive`]'s future once a session is
    /// resident, so the host's own task set is what polls it rather than a
    /// detached OS thread (see [`SessionDriver`]'s own module doc).
    pub session_driver: &'host dyn SessionDriver<'host>,
}

/// Forwards every [`WorkTracker`] call to a shared, reference-counted
/// tracker, so [`RegistrySeams::tracker`] can be handed to
/// [`super::session::Session::init`] (which needs an owned
/// `Box<dyn WorkTracker>`) once per session without cloning the tracker
/// itself or changing that signature.
///
/// This adapter is scoped to exactly the one case `start`/`recoverTmux` have:
/// `Box::new(SharedWorkTracker(seams.tracker.clone()))`.
pub(crate) struct SharedWorkTracker(pub(crate) Rc<dyn WorkTracker>);

impl WorkTracker for SharedWorkTracker {
    fn update(&self, live: bool) {
        self.0.update(live);
    }
}

/// The native backend on a host that can run terminals, once enough of its
/// dependencies exist to run one.
///
/// Carries the session table plus the [`RegistrySeams`] bundle every
/// dispatch method needs beyond its own per-call request data.
pub(crate) struct SupportedRegistry<'host> {
    /// A `None` slot is empty.
    sessions: [Option<SessionHandle>; MAX_SESSIONS],
    /// Zero means the slot's session, if any, is not currently referenced.
    references: [Rc<std::cell::Cell<usize>>; MAX_SESSIONS],
    recycle_cursor: usize,
    /// The host dependencies `start`, `recoverTmux`, and drive need beyond
    /// their own per-call request data. See [`RegistrySeams`].
    pub(crate) seams: RegistrySeams<'host>,
    pub(crate) recovery: RecoveredList,
}

impl<'host> SupportedRegistry<'host> {
    pub(crate) fn for_seams(seams: RegistrySeams<'host>) -> Self {
        Self {
            sessions: Default::default(),
            references: std::array::from_fn(|_| Rc::new(std::cell::Cell::new(0))),
            recycle_cursor: 0,
            seams,
            recovery: RecoveredList::default(),
        }
    }
}

impl<'host> SupportedRegistry<'host> {
    /// Takes the first empty slot; if the table is full, recycles the first
    /// slot, starting from `recycle_cursor`, that both nothing currently
    /// references and whose session reports [`Session::is_recyclable`].
    /// `None` when the table is full of sessions that are neither.
    pub(crate) async fn reserve(&mut self, session: SessionHandle) -> Option<Reservation> {
        for (index, entry) in self.sessions.iter_mut().enumerate() {
            if entry.is_some() {
                continue;
            }
            *entry = Some(session);
            self.references[index].set(1);
            return Some(Reservation { index, evicted: None });
        }

        for offset in 0..MAX_SESSIONS {
            let index = (self.recycle_cursor + offset) % MAX_SESSIONS;
            if self.references[index].get() != 0 {
                continue;
            }
            let Some(candidate) = self.sessions[index].clone() else {
                continue;
            };
            if !candidate.lock().await.is_recyclable() {
                continue;
            }
            self.sessions[index] = Some(session);
            self.references[index].set(1);
            self.recycle_cursor = (index + 1) % MAX_SESSIONS;
            return Some(Reservation {
                index,
                evicted: Some(candidate),
            });
        }

        None
    }

    /// Undoes a [`Self::reserve`] that must be given up: retries, sleeping [`WAIT_POLL`]
    /// between attempts, until `index` still holds exactly `session` with no other reference
    /// outstanding, then empties the slot.
    pub(crate) async fn remove_owned(&mut self, index: usize, session: &SessionHandle, timer: &dyn Timer) {
        loop {
            let still_owned = self.sessions[index]
                .as_ref()
                .is_some_and(|existing| Rc::ptr_eq(existing, session));
            if still_owned && self.references[index].get() == 1 {
                self.sessions[index] = None;
                self.references[index].set(0);
                return;
            }
            timer.sleep(WAIT_POLL).await;
        }
    }

    /// A match's reference count goes up by one; the caller gives it back through
    /// [`Self::release_reference`].
    pub(crate) async fn find(&mut self, session_id: &SessionId) -> Option<SessionReference> {
        for (index, entry) in self.sessions.iter().enumerate() {
            let Some(session) = entry else { continue };
            if session.lock().await.session_id() != *session_id {
                continue;
            }
            self.references[index].set(self.references[index].get() + 1);
            return Some(SessionReference {
                index,
                session: Rc::clone(session),
            });
        }
        None
    }

    pub(crate) fn own_reference(&self, reference: SessionReference) -> OwnedSessionReference {
        debug_assert!(
            self.sessions[reference.index]
                .as_ref()
                .is_some_and(|session| Rc::ptr_eq(session, &reference.session))
        );
        OwnedSessionReference {
            session: reference.session,
            count: Rc::clone(&self.references[reference.index]),
        }
    }

    /// Every session this table holds, by id.
    pub(crate) async fn held_session_ids(&self) -> Vec<SessionId> {
        let mut ids = Vec::new();
        for session in self.sessions.iter().flatten() {
            ids.push(session.lock().await.session_id());
        }
        ids
    }

    pub(crate) fn release_reference(&mut self, index: usize, session: &SessionHandle) {
        let Some(existing) = self.sessions[index].as_ref() else {
            return;
        };
        if !Rc::ptr_eq(existing, session) {
            return;
        }
        debug_assert!(
            self.references[index].get() > 0,
            "a released reference was already at zero"
        );
        self.references[index].set(self.references[index].get() - 1);
    }

    pub(crate) fn drain(&mut self) -> Vec<SessionHandle> {
        self.references = std::array::from_fn(|_| Rc::new(std::cell::Cell::new(0)));
        self.recycle_cursor = 0;
        std::mem::take(&mut self.sessions).into_iter().flatten().collect()
    }
}

/// Why [`finalize_recovered_native_close`] could not confirm or signal a
/// recovered native session's process.
#[derive(Debug, PartialEq, thiserror::Error)]
pub enum FinalizeRecoveredNativeCloseError {
    /// The persisted token could not be parsed, or the host could not say
    /// whether the pid still names the run that token was captured from.
    #[error("the recovered process's identity could not be confirmed")]
    ProcessIdentityUnavailable,
    /// Signalling the process failed for a reason other than it already
    /// being gone or already belonging to someone else.
    #[error(transparent)]
    Process(#[from] BackgroundProcessError),
}

/// # Errors
///
/// [`FinalizeRecoveredNativeCloseError`] when the recovered process's
/// identity cannot be confirmed, or signalling it fails for any other
/// reason.
pub(crate) fn finalize_recovered_native_close(
    processes: &dyn BackgroundProcesses,
    record: &Record,
) -> Result<(), FinalizeRecoveredNativeCloseError> {
    let Some(pid) = record.pid.as_deref() else {
        return Ok(());
    };
    let Some(token_text) = record.process_token.as_deref() else {
        return Ok(());
    };
    let Ok(token) = token_text.parse::<ProcessInstanceToken>() else {
        return Err(FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable);
    };
    match processes.match_token(pid, &token) {
        TokenMatch::Missing | TokenMatch::Mismatched => return Ok(()),
        TokenMatch::Unavailable => {
            return Err(FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable);
        }
        TokenMatch::Matched => {}
    }
    match processes.signal_process(pid, &token) {
        Ok(()) => Ok(()),
        Err(BackgroundProcessError::IdentityMismatch | BackgroundProcessError::ProcessNotFound) => Ok(()),
        Err(BackgroundProcessError::IdentityIndeterminate) => {
            Err(FinalizeRecoveredNativeCloseError::ProcessIdentityUnavailable)
        }
        Err(other) => Err(other.into()),
    }
}

/// Why [`finalize_recovered_close_backend`] could not finish closing a
/// recovered record's backend.
#[derive(Debug, thiserror::Error)]
pub enum FinalizeRecoveredCloseBackendError {
    /// The native branch, [`finalize_recovered_native_close`].
    #[error(transparent)]
    Native(#[from] FinalizeRecoveredNativeCloseError),
    /// The tmux branch, [`cleanup_owned_namespace_checked`].
    #[error(transparent)]
    Tmux(#[from] CleanupOwnedNamespaceCheckedError),
}

/// # Errors
///
/// [`FinalizeRecoveredCloseBackendError`] when the record's backend is
/// native and [`finalize_recovered_native_close`] fails, or when it is tmux
/// and [`cleanup_owned_namespace_checked`] fails.
pub(crate) async fn finalize_recovered_close_backend(
    seams: &NamespaceSeams<'_>,
    durable_root: &str,
    transport_root: &str,
    record: &Record,
) -> Result<(), FinalizeRecoveredCloseBackendError> {
    match record.backend {
        Backend::Native => {
            finalize_recovered_native_close(seams.background_processes, record)?;
            Ok(())
        }
        Backend::Tmux => {
            let authenticated_process_identity =
                record
                    .pid
                    .as_ref()
                    .zip(record.process_token.as_ref())
                    .map(|(pid, process_token)| AuthenticatedProcessIdentity {
                        pid: pid.clone(),
                        process_token: process_token.clone(),
                    });
            cleanup_owned_namespace_checked(
                seams,
                durable_root,
                transport_root,
                &record.backend_identity,
                authenticated_process_identity,
            )
            .await?;
            Ok(())
        }
    }
}

/// Why [`require_close_candidate`] could not confirm `outcome` committed a
/// close.
#[derive(Debug, thiserror::Error)]
pub(crate) enum RequireCloseCandidateError {
    /// The previous close is what is on disk; the commit itself failed with
    /// this error.
    #[error("the previous close stands: {0}")]
    Previous(#[source] StoreError),
    /// Reconciliation could not settle which close stands, last failing
    /// with this error.
    #[error("close reconciliation could not settle: {0}")]
    Indeterminate(#[source] StoreError),
}

/// Turns a close-commit outcome into a result.
///
/// # Errors
///
/// [`RequireCloseCandidateError`] when the previous close is what stands, or
/// reconciliation could not settle which one does.
pub(crate) fn require_close_candidate(
    outcome: CloseCommitOutcome,
) -> Result<Option<StoreError>, RequireCloseCandidateError> {
    match outcome {
        CloseCommitOutcome::Previous(error) => Err(RequireCloseCandidateError::Previous(error)),
        CloseCommitOutcome::Candidate(deferred) => Ok(deferred),
        CloseCommitOutcome::Indeterminate(error) => Err(RequireCloseCandidateError::Indeterminate(error)),
    }
}

/// The native backend used on a host that cannot run terminals at all.
#[derive(Debug, Clone, Copy, Default)]
pub struct UnsupportedRegistry;

#[async_trait(?Send)]
impl TerminalBackend for UnsupportedRegistry {
    type Error = MissingTerminalAuthorityError;
    type Pending = std::convert::Infallible;
    type Polled = std::convert::Infallible;

    async fn begin_authorized(
        &mut self,
        request: &ActionRequest,
        _cancelled: &CancelToken,
    ) -> Result<Step<Self::Pending>, Self::Error> {
        Ok(Step::Done(ActionOutcome::Failure(StructuredError {
            action: request.action(),
            code: StructuredErrorCode::UnsupportedHost,
            session_id: None,
            retryable: false,
        })))
    }

    async fn poll_pending(_pending: &mut Self::Pending, _cancelled: &CancelToken) -> PollStep<Self::Polled> {
        unreachable!("a host that cannot run terminals never begins a pending action")
    }

    // Do not capture impossible completion values in an async state machine.
    fn finish_authorized<'life0, 'async_trait>(
        &'life0 mut self,
        pending: Self::Pending,
        _polled: Self::Polled,
    ) -> futures_util::future::LocalBoxFuture<'async_trait, Result<ActionOutcome, Self::Error>>
    where
        'life0: 'async_trait,
        Self: 'async_trait,
    {
        match pending {}
    }
}

/// A [`ProcessSpawn`] fixture no test built on [`test_seams`] exercises:
/// nothing [`test_seams`] feeds today ([`SupportedRegistry::reserve`],
/// `find`, `release_reference`, `drain`, `wait`, `with_session`) drives a
/// tmux launch. A test that starts doing so must supply host-owned
/// [`crate::tmux_session::BackendSeams`] so the request cannot provide its
/// own authorization evidence.
#[cfg(test)]
struct NoProcessSpawn;

#[cfg(test)]
#[async_trait::async_trait]
impl trogonai_harness_host::ProcessSpawn for NoProcessSpawn {
    async fn run(
        &self,
        _command: trogonai_harness_host::Command,
    ) -> Result<trogonai_harness_host::ProcessOutput, trogonai_harness_host::ProcessError> {
        unreachable!("no test built on `test_seams` spawns a process")
    }
}

/// A [`ProfileCapacity`] fixture that always admits, mirroring
/// `Session::for_tests`'s own `AlwaysAdmitsForTests` in `session.rs`
/// (private to that file, so this is a separate, equivalent fake rather than
/// a shared one).
#[cfg(test)]
struct AlwaysAdmitsCapacity;

#[cfg(test)]
impl ProfileCapacity for AlwaysAdmitsCapacity {
    fn ensure_profile_capacity<'a>(
        &'a self,
        _session_id: &'a SessionId,
        _additional_bytes: u64,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), StoreError>> + Send + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

/// A [`RegistrySeams`] fixture for tests that never read past
/// [`SupportedRegistry::reserve`]/`find`/`release_reference`/`drain`/`wait`/
/// `with_session` into a path that actually exercises one of these seams.
/// Every fake here either does nothing or refuses outright, so a test that
/// unexpectedly reaches one fails loudly instead of silently succeeding.
///
/// Leaked to `'static` so every caller's `RegistrySeams<'static>` shares one
/// set of fakes without threading lifetimes through test bodies; this is a
/// test-only, intentional leak; not a pattern to carry into production code.
#[cfg(test)]
pub(crate) fn test_seams() -> RegistrySeams<'static> {
    let clock: &'static FixedClock = Box::leak(Box::new(FixedClock::new()));
    let timer: &'static FixedTimer = Box::leak(Box::new(FixedTimer::on(clock.clone())));
    let entropy: &'static FixedEntropy = Box::leak(Box::new(FixedEntropy::zeroed()));
    let running_executable: &'static FixedExecutable = Box::leak(Box::new(FixedExecutable::unknown()));
    let terminal_sessions: &'static ScriptedTerminalSessions = Box::leak(Box::new(ScriptedTerminalSessions::new()));
    let files: &'static MemoryFileSystem = Box::leak(Box::new(MemoryFileSystem::new()));
    let resolver: &'static PathResolver = Box::leak(Box::new(PathResolver::new(Arc::new(MemoryFileSystem::new()))));
    let roots: &'static NoPrivateRoots = Box::leak(Box::new(NoPrivateRoots));
    let profile_capacity: &'static AlwaysAdmitsCapacity = Box::leak(Box::new(AlwaysAdmitsCapacity));

    let tmux_private_files: &'static NoPrivateFiles = Box::leak(Box::new(NoPrivateFiles));
    let tmux_processes: &'static NoProcessSpawn = Box::leak(Box::new(NoProcessSpawn));
    let tmux_background_processes: &'static UnavailableProcesses = Box::leak(Box::new(UnavailableProcesses));
    let tmux_listeners: &'static NoPrivateListeners = Box::leak(Box::new(NoPrivateListeners));
    let tmux_environment: &'static NoEnvironment = Box::leak(Box::new(NoEnvironment));
    let tracer: &'static Arc<Tracer> = Box::leak(Box::new(Arc::new(Tracer::disabled())));

    let environment: &'static NoEnvironment = tmux_environment;
    let session_driver: &'static RecordingDriver<'static> = Box::leak(Box::new(RecordingDriver::default()));

    let tmux: &'static TmuxBackendSeams<'static> = Box::leak(Box::new(TmuxBackendSeams {
        files,
        private_files: tmux_private_files,
        processes: tmux_processes,
        background_processes: tmux_background_processes,
        roots,
        listeners: tmux_listeners,
        clock,
        timer,
        environment: tmux_environment,
        tracer,
    }));

    RegistrySeams {
        roots,
        capability_mode: CapabilityMode::Writable,
        configured_login_shell: None,
        target_os: TargetOs::Linux,
        options: Options::default(),
        entropy,
        clock,
        timer,
        profile_capacity,
        files,
        resolver,
        running_executable,
        terminal_sessions,
        tmux,
        host_identity: crate::store::owner_fixture::instance_identity(0x7e, 4242),
        durable_root: "/durable".to_string(),
        transport_root: "/transport".to_string(),
        tracker: Rc::new(super::work_tracker::tests::SilentTracker),
        environment,
        session_driver,
    }
}

#[cfg(test)]
mod tests;
