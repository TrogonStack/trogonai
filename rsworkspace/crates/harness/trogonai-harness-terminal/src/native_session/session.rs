//! Native terminal session lifecycle and recovery.

use std::cell::Cell;
use std::num::{NonZeroU16, NonZeroU32};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use futures_channel::oneshot;
use futures_util::future::join4;
use futures_util::lock::Mutex;
use trogonai_harness_host::background_process::BackgroundProcesses;
use trogonai_harness_host::cancel::CancelToken;
use trogonai_harness_host::clock::{Clock, Timer};
use trogonai_harness_host::process::{Command as HostCommand, ExitStatus};
use trogonai_harness_host::terminal_session::{
    TerminalEvents, TerminalHandle, TerminalLaunch, TerminalSessionError, TerminalSessions, TerminalSize,
};
use trogonai_harness_host::{
    AgentIdentity, Entropy, Environment, ExecutablePathError, PrivateConnection, PrivateFileError, ProcessGroupId,
    ProcessId, ProcessLineage, Received, RunningExecutable, Signal as HostSignal, SignalError,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::login_shell::ShellKind;
use trogonai_harness_permissions::shell_bootstrap;
use trogonai_harness_permissions::shell_invocation::{self, InvocationError};
use trogonai_harness_session::child_store::SessionChildCapability;
use trogonai_harness_tooling::ProcessTree;
use trogonai_harness_types::ProcessInstanceToken;
use trogonai_harness_types::SessionId;
use trogonai_harness_types::process_token::TokenMatch;
use trogonai_harness_types::time::UnixMillis;

use crate::authority::AllowedControls;
use crate::checkpoint::{CheckpointChecksum, CheckpointEnvelope, CheckpointTooLargeError};
use crate::cursor::RawCursor;
use crate::engine::{
    CHECKPOINT_SCHEMA_REVISION, FeedMode, Grid, InvalidGridSizeError, checkpoint::InvalidEngineCheckpointError,
};
use crate::host::maybe_delay_for_test;
use crate::input::Signal;
use crate::lifecycle::{Action, Lifecycle, LifecycleEvent};
use crate::render::Dimensions;
use crate::request::{StartPersistence, StartRequest, StartTarget, StartWait};
use crate::result::{ReturnOutcome, SessionFacts, StartResult, StructuredErrorCode, WaitResult};
use crate::shell::{Backend, ReturnCondition, ShellSpec};
use crate::store::Options;
use crate::store::PersistedTermination;
use crate::store::durable_session::{
    CreateInput, DurableSession, ProfileCapacity, RecoveredExecutionScope, StoreError,
};
use crate::store::owner_identity::OwnerIdentity;
use crate::store::profile_store::ResidentDurable;
use crate::store::proof::Authorization;
use crate::text::{MatchPattern, NotBoundedTextError, ShellPath};
use crate::tmux_session::{
    AcceptCaptureError, Backend as TmuxBackend, BackendSeams as TmuxBackendSeams, BeginCaptureError,
    CaptureScreenError, CleanupOwnedNamespaceWithEvidenceError, InspectPaneError, InvalidTmuxBackendIdentityError,
    LauncherConfig, LifecycleFrame, LifecycleKind, LoadManifestError, LoadOwnedManifestError, LoadShellIdentityError,
    OwnedSessionPresentError, Paths as TmuxPaths, ReadLifecycleError, RecoverTmuxBackendError, ScreenCapture,
    ShellIdentityError, StartTmuxBackendError, TmuxRecoveryIdentityUnavailableError, TmuxRecoveryReplacedError,
    ValidateOwnedPaneError,
};
#[cfg(test)]
use crate::tmux_session::{
    MalformedTmuxLifecycleError, MalformedTmuxManifestError, MalformedTmuxPaneError, MalformedTmuxShellIdentityError,
    TmuxRecoveryMissingError, TmuxRecoveryShellIdentityMissingError,
};

use super::launch::pinned_shell;
use super::outcome_from_term;
use super::projected_facts;
use super::recovery::{ProcessGroupDelivery, SignalTarget, matches_signal_target, terminal_signal_completed};
use super::replay::{ReconstructEngineError, reconstruct_engine};
use super::tmux_frames::{tmux_shell_pid, tmux_startup_frame_count, tmux_terminal_frame};
use super::work_tracker::WorkTracker;
use super::{ControlFrame, ControlKind, StartupFailure};

#[cfg(test)]
use crate::attention::ActorRole;
#[cfg(test)]
use crate::authority::{AuthorityGeneration, AuthorityGrant, HolderProof, Principal};
use crate::native_session::constants::WAIT_POLL;
#[cfg(test)]
use crate::{AuthorityText, TerminalLifetime, TransportRole};
#[cfg(test)]
use std::future::Future;
#[cfg(test)]
use std::pin::Pin;
#[cfg(test)]
use trogonai_harness_host::private_state::PrivateDirHandle;
#[cfg(test)]
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
#[cfg(test)]
use trogonai_harness_session::child_store::Mode;

/// What ended a [`Session::drive_until`] wait.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum DriveOutcome {
    /// The condition it was waiting for became true.
    Reached,
    /// Something asked the wait to stop before the condition held.
    Cancelled,
    /// The condition never held before the wait's time ran out.
    SafetyCeiling,
}

/// Where a startup command boundary is, on its way to being crossed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum BoundaryState {
    /// No boundary has been asked for.
    Idle,
    /// A boundary was asked for, and output has not reached it yet.
    Requested,
    /// Output reached the boundary that was asked for.
    Reached,
}

impl BoundaryState {
    /// Whether a boundary that was asked for has been reached.
    pub(crate) const fn is_done(self) -> bool {
        matches!(self, Self::Reached)
    }
}

struct ResidentTerminalHandle {
    control: Arc<dyn TerminalHandle>,
    events: Option<TerminalEvents>,
}

impl ResidentTerminalHandle {
    fn new(mut handle: Box<dyn TerminalHandle>) -> Self {
        let events = handle.events();
        Self {
            control: Arc::from(handle),
            events,
        }
    }

    fn events(&mut self) -> Option<TerminalEvents> {
        self.events.take()
    }
}

impl std::ops::Deref for ResidentTerminalHandle {
    type Target = dyn TerminalHandle;

    fn deref(&self) -> &Self::Target {
        self.control.as_ref()
    }
}

/// The pty-backed session behind one `trogonai-harness-terminal` session id.
pub(crate) struct Session {
    lifecycle: Lifecycle,
    live_counted: bool,
    start_failure: Option<StructuredErrorCode>,
    child_pid: Option<ProcessId>,
    child_token: Option<ProcessInstanceToken>,
    tracker: Box<dyn WorkTracker>,
    /// A plain field once one actor owns the whole `Session`: `Session::drive` is its only
    /// writer, setting it when the output sub-future starts and clearing it when that
    /// sub-future ends, so nothing needs atomic access to it. Callers reached through the
    /// shared `Rc<Mutex<Session>>` at a different tick than `drive`'s own poll loop, such as
    /// [`Session::establish_startup_boundary`], read it as the output sub-future's liveness.
    output_active: bool,
    boundary: BoundaryState,
    backend_detaching: bool,
    /// Owned outright now that [`DurableSession`] has landed: the session's persisted state
    /// belongs to the session, not to something it points back at.
    durable: DurableSession,
    /// Owned directly now that `Session` is whole: [`Session::checkpoint`] reads this field
    /// rather than taking an `engine: &Grid` parameter, which was a stopgap from before
    /// `Session` existed as a complete struct.
    engine: Grid,
    dimensions: Dimensions,
    screen_available: bool,
    shell_ready_seen: bool,
    tmux_lifecycle_index: usize,
    recovered_start_identity: bool,
    /// `tmux_session::Backend` is aliased on import to avoid colliding with
    /// [`crate::shell::Backend`], an unrelated enum of the same name naming what runs a session
    /// at all (native pty or tmux) rather than the tmux backend's own state.
    tmux_backend: Option<TmuxBackend>,
    tmux_capture: Option<Box<dyn PrivateConnection>>,
    /// [`Session::launch_native`] is this field's only writer; `actions.rs`'s upcoming
    /// `write`/`resize`/`signal`/`close` methods read it directly once that module lands, since
    /// a child module of `session.rs` sees this field without it being made public.
    native_handle: Option<ResidentTerminalHandle>,
    term: Option<ExitStatus>,
    /// Neither setter nor reader lands here: both are child modules of this one and read/write
    /// the field directly, the same way they already do for `native_handle`.
    input_quiesced: bool,
    close_committed: bool,
    // Closing may yield to backend events without admitting another close.
    close_gate: std::rc::Rc<futures_util::lock::Mutex<()>>,
    /// Set once a launch or recovery attempt has actually handed the backend
    /// to [`Session::drive`]; read by
    /// [`Session::cleanup_definitive_tmux_recovery_attempt`],
    /// [`Session::deinit`], [`Session::deinit_recovery_attempt`], and
    /// [`Session::finalize_backend`] to tell a still-being-validated
    /// recovery attempt apart from a session already running. Nothing in
    /// this pass sets it back to `true`: the setter side lives in
    /// `Session::launch_tmux`/`Session::recover_tmux`, both still blocked on
    /// a `DurableSession` accessor this pass does not have (see this
    /// module's report to team-lead).
    backend_started: bool,
    /// Read externally (by the registry that owns this session, once it grows the rollback this
    /// guards) after a failed [`Session::launch`]/[`Session::launch_tmux`] to tell apart a
    /// launch that never handed the backend's release marker to the shell from one that did:
    /// only the former still needs `DurableSession::rollback_unreleased_start`.
    child_released: bool,
    command: Option<String>,
    command_start_cursor: Option<RawCursor>,
    startup_match: Option<MatchPattern>,
    startup_match_seen: bool,
    last_output_ms: UnixMillis,
}

/// The host capabilities [`Session::drive`] needs beyond what `Session`
/// itself owns, bundled so the method does not grow an unwieldy argument
/// list, the same per-call shape [`crate::tmux_session::BackendSeams`]
/// already uses.
///
/// A caller of `drive` supplies them per call instead.
pub(crate) struct DriveSeams<'a> {
    /// What a driven wait sleeps on between polls of its condition.
    pub(crate) timer: &'a dyn Timer,
    /// What a driven pass reads the current time from.
    pub(crate) clock: &'a dyn Clock,
    /// Captures the started child's identity for
    /// [`Session::publish_started`], forwarded to the control sub-future's
    /// own [`ControlSeams`].
    pub(crate) processes: &'a dyn BackgroundProcesses,
    /// Bounds [`Session::set_term`]'s final checkpoint and
    /// [`Session::append_output`]'s own checkpoint, forwarded to both the
    /// output and the control sub-future's seams.
    pub(crate) profile: &'a dyn ProfileCapacity,
    /// Reads the tmux backend's lifecycle history, stops its capture, and
    /// kills it, forwarded to the control sub-future's own [`ControlSeams`]
    /// and used directly wherever the control sub-future reaches the
    /// backend outside of [`Session::handle_control`].
    pub(crate) tmux: &'a TmuxBackendSeams<'a>,
    pub(crate) environment: &'a dyn Environment,
    /// Kills the recorded child once the session has run past its timeout.
    pub(crate) lineage: &'a dyn ProcessLineage,
}

/// The host capabilities [`Session::handle_control`] needs beyond what
/// `Session` itself owns, bundled the same per-call way [`DriveSeams`]
/// bundles what [`Session::drive`] needs.
pub(crate) struct ControlSeams<'a> {
    /// What [`Session::establish_startup_boundary`]'s wait sleeps on.
    pub(crate) timer: &'a dyn Timer,
    /// What [`Session::establish_startup_boundary`]'s wait reads the current
    /// time from.
    pub(crate) clock: &'a dyn Clock,
    /// Captures the started child's identity for
    /// [`Session::publish_started`].
    pub(crate) processes: &'a dyn BackgroundProcesses,
    /// Bounds [`Session::set_term`]'s final checkpoint.
    pub(crate) profile: &'a dyn ProfileCapacity,
    /// Releases a recovered tmux command for
    /// [`Session::release_command_evaluation`].
    pub(crate) tmux: &'a TmuxBackendSeams<'a>,
}

/// The session disappeared while a caller was waiting for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionLost;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ProcessIdentityUnavailable;

/// The recovered lifecycle is missing its prepared frame or contains an invalid frame sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
#[error("a recovered tmux lifecycle history does not form a legal sequence")]
pub struct InvalidTmuxLifecycleError;

/// The name [`InvalidTmuxLifecycleError`] had before every error type ended in `Error`.
pub type InvalidTmuxLifecycle = InvalidTmuxLifecycleError;

/// Why [`Session::checkpoint`] could not save a screen.
#[derive(Debug, thiserror::Error)]
pub(crate) enum SessionCheckpointError {
    /// `applied_cursor` is not where the session's output currently stands.
    #[error("a checkpoint may only be taken at the session's own output cursor")]
    InvalidCheckpoint,
    /// The engine could not turn itself into a payload to save.
    #[error(transparent)]
    Engine(#[from] InvalidEngineCheckpointError),
    /// The payload's length cannot be described by an envelope.
    #[error("a checkpoint payload of {0} bytes cannot be described by an envelope")]
    InvalidPayloadLength(usize),
    /// The payload is longer than an envelope may describe.
    #[error(transparent)]
    TooLarge(#[from] CheckpointTooLargeError),
    /// The checkpoint could not be written down.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// Why [`Session::init`] could not build a session.
#[derive(Debug, thiserror::Error)]
pub(crate) enum InitSessionError {
    /// `request.shell` could not be resolved to a shell this host starts.
    #[error(transparent)]
    Shell(#[from] InvocationError),
    /// The durable session backing it could not be created.
    #[error(transparent)]
    Store(#[from] StoreError),
}

/// trogonai-harness-terminal has no existing wiring from a request's [`ShellSpec`] to
/// [`shell_invocation::resolve`]: the only production caller of
/// `configuredLoginShellInto` is [`trogonai_harness_host_native::login_shell::LoginShellLookup`],
/// which is a dev-only dependency of this crate, so the actual password
/// database lookup happens at this session's composition root and arrives
/// here already resolved, as `configured_login_shell`.
fn resolve_request_shell(
    configured_login_shell: Option<&Path>,
    shell: &ShellSpec,
    target_os: TargetOs,
) -> Result<PathBuf, InvocationError> {
    Ok(
        shell_invocation::resolve(configured_login_shell, &to_invocation_spec(shell), target_os)?
            .path()
            .to_path_buf(),
    )
}

/// The `crate::shell::ShellSpec` a request or [`pinned_shell`] carries, as
/// the [`shell_invocation::ShellSpec`] `shell_invocation::resolve` takes.
///
/// Shared by [`resolve_request_shell`] and [`Session::launch_tmux`], the
/// port's two callers of `shell_resolver.resolve`.
fn to_invocation_spec(shell: &ShellSpec) -> shell_invocation::ShellSpec {
    match shell {
        ShellSpec::UserLogin => shell_invocation::ShellSpec::UserLogin,
        ShellSpec::Executable { path, clean_start } => shell_invocation::ShellSpec::Executable {
            path: PathBuf::from(path.as_str()),
            clean_start: *clean_start,
        },
    }
}

/// Why [`Session::init_recovered`] could not bring a recovered session back.
#[derive(Debug, thiserror::Error)]
pub enum InitRecoveredError {
    /// [`DurableSession::load_recovery_execution_scope`] refused recovery
    /// outright: a revoked authority or a mismatched holder proof.
    #[error(transparent)]
    ExecutionScope(#[from] StoreError),
    /// [`reconstruct_engine`] failed with something its own
    /// fallback-to-a-fresh-grid path does not cover.
    #[error(transparent)]
    Engine(#[from] ReconstructEngineError),
    /// The record's own dimensions cannot back a fresh grid, on the
    /// fallback-to-a-fresh-grid path.
    #[error(transparent)]
    InvalidGridSizeError(#[from] InvalidGridSizeError),
}

/// Why [`Session::launch_tmux`] could not start a tmux-backed session.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LaunchTmuxError {
    /// The session's own recorded shell path is not one `ShellPath` bounds.
    ///
    /// Unreachable in practice: [`Session::init`] only ever wrote this
    /// string from an already-resolved [`shell_invocation::resolve`] path,
    /// which is bounded the same way. Named here rather than assumed away,
    /// since nothing enforced that bound at the point the string was
    /// written.
    #[error(transparent)]
    ShellPath(#[from] NotBoundedTextError),
    /// The recorded shell could not be resolved to an argument vector.
    #[error(transparent)]
    Invocation(#[from] InvocationError),
    /// This host cannot say where its own executable is.
    #[error(transparent)]
    Executable(#[from] ExecutablePathError),
    /// The session's backend identity does not name a valid artifact path
    /// prefix.
    #[error(transparent)]
    Paths(#[from] InvalidTmuxBackendIdentityError),
    /// The tmux backend itself could not be started.
    #[error(transparent)]
    Start(#[from] StartTmuxBackendError),
    /// The backend's capture could not be armed.
    #[error(transparent)]
    BeginCapture(#[from] BeginCaptureError),
    /// The backend's capture could not be accepted once armed.
    #[error(transparent)]
    AcceptCapture(#[from] AcceptCaptureError),
    /// The prepared shell could not be released to start.
    #[error(transparent)]
    Release(#[from] PrivateFileError),
}

/// Why [`Session::launch_native`] could not start a native pty-backed
/// session.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LaunchNativeError {
    /// The session's own recorded shell path is not one `ShellPath` bounds.
    ///
    /// Unreachable in practice for the same reason [`LaunchTmuxError::ShellPath`]
    /// is: [`Session::init`] only ever wrote this string from an
    /// already-resolved [`shell_invocation::resolve`] path.
    #[error(transparent)]
    ShellPath(#[from] NotBoundedTextError),
    /// The recorded shell could not be resolved to an argument vector.
    #[error(transparent)]
    Invocation(#[from] InvocationError),
    /// The seam could not open a terminal for this launch.
    #[error(transparent)]
    Terminal(#[from] TerminalSessionError),
}

/// Why [`Session::launch`] could not start a session.
#[derive(Debug, thiserror::Error)]
pub(crate) enum LaunchError {
    /// The `.native` arm failed.
    #[error(transparent)]
    Native(#[from] LaunchNativeError),
    /// The `.tmux` arm failed.
    #[error(transparent)]
    Tmux(#[from] LaunchTmuxError),
}

/// The tmux pane a recovering session found is dead, and the recorded
/// lifecycle history never reached a terminal frame for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the tmux pane ended without a recorded terminal outcome")]
pub struct TmuxCompletionUnavailableError;

/// The name [`TmuxCompletionUnavailableError`] had before every error type ended in `Error`.
pub type TmuxCompletionUnavailable = TmuxCompletionUnavailableError;

/// A recovering session could not pause its child around a screen capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the recorded child process could not be paused for recovery")]
pub struct TmuxChildIdentityUnavailableError;

/// The name [`TmuxChildIdentityUnavailableError`] had before every error type ended in `Error`.
pub type TmuxChildIdentityUnavailable = TmuxChildIdentityUnavailableError;

/// Why [`Session::reanchor_tmux_screen`] could not settle the session on
/// what a freshly recovered tmux pane now shows.
#[derive(Debug, thiserror::Error)]
pub enum ReanchorTmuxScreenError {
    /// The durable store's own raw-gap or resize bookkeeping refused.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// The engine could not be resized to the pane's own dimensions.
    #[error(transparent)]
    Grid(#[from] InvalidGridSizeError),
    /// The captured pane lacks the screen facts required for reconstruction.
    #[error("tmux reported the pane's modes exactly, which this reanchor cannot settle on")]
    ScreenFactsUnavailable,
}

/// Why [`Session::recover_tmux`] could not resume a session's tmux backend.
#[derive(Debug, thiserror::Error)]
pub enum RecoverTmuxError {
    /// This host cannot say where its own executable is.
    #[error(transparent)]
    Executable(#[from] ExecutablePathError),
    /// The backend itself could not be recovered.
    #[error(transparent)]
    Backend(#[from] RecoverTmuxBackendError),
    /// The backend's lifecycle history could not be read.
    #[error(transparent)]
    Lifecycle(#[from] ReadLifecycleError),
    /// The pane is dead and no terminal frame ever recorded why.
    #[error(transparent)]
    CompletionUnavailable(#[from] TmuxCompletionUnavailableError),
    /// The backend's shell identity could not be read.
    #[error(transparent)]
    ShellIdentity(#[from] ShellIdentityError),
    /// The pane, or the process behind it, is not the one the runtime recorded
    /// owning.
    #[error(transparent)]
    Replaced(#[from] TmuxRecoveryReplacedError),
    /// This host cannot say what the recorded process identity refers to.
    #[error(transparent)]
    IdentityUnavailable(#[from] TmuxRecoveryIdentityUnavailableError),
    /// The recorded child could not be paused around the screen capture
    /// below.
    #[error(transparent)]
    ChildIdentityUnavailable(#[from] TmuxChildIdentityUnavailableError),
    /// The pane's screen could not be captured.
    #[error(transparent)]
    ScreenCapture(#[from] CaptureScreenError),
    /// The captured screen could not be reanchored.
    #[error(transparent)]
    Reanchor(#[from] ReanchorTmuxScreenError),
    /// The recorded lifecycle history did not apply.
    #[error(transparent)]
    ApplyFrames(#[from] InvalidTmuxLifecycleError),
    /// The now-finished backend could not be cleaned up.
    #[error(transparent)]
    Cleanup(#[from] CleanupOwnedNamespaceWithEvidenceError),
    /// The backend's capture could not be armed.
    #[error(transparent)]
    BeginCapture(#[from] BeginCaptureError),
    /// The backend's capture could not be accepted once armed.
    #[error(transparent)]
    AcceptCapture(#[from] AcceptCaptureError),
    /// The prepared shell could not be released to start.
    #[error(transparent)]
    Release(#[from] PrivateFileError),
}

impl RecoverTmuxError {
    /// `TmuxRecoveryManifestMissingError` (`tmux_session/ownership.rs`) has no arm here: it is
    /// [`crate::tmux_session::CleanupOwnedNamespaceCheckedError`]'s alone, raised by
    /// `cleanup_owned_namespace_checked`, which `Session::recover_tmux` never calls (it calls
    /// `cleanup_owned_namespace_with_evidence` instead, whose error nests under this enum's
    /// `Cleanup` variant and cannot carry it).
    pub(crate) fn is_definitive_recovery_loss(&self) -> bool {
        matches!(
            self,
            Self::Backend(RecoverTmuxBackendError::Missing(_))
                | Self::Replaced(_)
                | Self::Backend(RecoverTmuxBackendError::Ownership(OwnedSessionPresentError::Replaced(
                    _
                )))
                | Self::Backend(RecoverTmuxBackendError::Pane(ValidateOwnedPaneError::Replaced(_)))
                | Self::CompletionUnavailable(_)
                | Self::Lifecycle(ReadLifecycleError::Malformed(_))
                | Self::ShellIdentity(ShellIdentityError::Load(LoadShellIdentityError::Malformed(_)))
                | Self::Backend(RecoverTmuxBackendError::Manifest(LoadOwnedManifestError::Load(
                    LoadManifestError::Malformed(_)
                )))
                | Self::Backend(RecoverTmuxBackendError::Pane(ValidateOwnedPaneError::Malformed(_)))
                | Self::ScreenCapture(CaptureScreenError::Pane(InspectPaneError::Malformed(_)))
                | Self::ShellIdentity(ShellIdentityError::Missing(_))
        )
    }
}

/// The host capabilities [`Session::recover_tmux`] and
/// [`Session::reanchor_tmux_screen`] need beyond what `Session` itself
/// owns, bundled the same per-call way [`DriveSeams`] bundles what
/// [`Session::drive`] needs. Every field here except `lineage` is also a
/// field of [`DriveSeams`]; `lineage` is the addition, since only a
/// recovery's pause-around-capture (via [`Session::signal_native`]) needs
/// it.
pub(crate) struct RecoverTmuxSeams<'a> {
    /// What a recovery's own waits sleep on between polls.
    pub(crate) timer: &'a dyn Timer,
    /// What a recovery reads the current time from.
    pub(crate) clock: &'a dyn Clock,
    /// Bounds the resize [`Session::reanchor_tmux_screen`] may make.
    pub(crate) profile: &'a dyn ProfileCapacity,
    /// Pauses and resumes the recorded child around the screen capture.
    pub(crate) lineage: &'a dyn ProcessLineage,
    /// Every tmux backend operation this recovery runs.
    pub(crate) tmux: &'a TmuxBackendSeams<'a>,
}

impl Session {
    /// # Errors
    ///
    /// An [`InitSessionError`] naming whichever of shell resolution or
    /// durable-session creation failed.
    #[expect(
        clippy::too_many_arguments,
        reason = "Explicit host seams preserve ownership boundaries at the call site."
    )]
    pub(crate) async fn init(
        tracker: Box<dyn WorkTracker>,
        capability: SessionChildCapability,
        host_identity: &OwnerIdentity,
        id: SessionId,
        request: &StartRequest,
        persistence: StartPersistence,
        configured_login_shell: Option<&Path>,
        target_os: TargetOs,
        options: Options,
        entropy: &dyn Entropy,
        profile: &dyn ProfileCapacity,
        now: UnixMillis,
    ) -> Result<Self, InitSessionError> {
        let shell = resolve_request_shell(configured_login_shell, request.shell(), target_os)?;
        let wait = match request.target() {
            StartTarget::Shell { wait } => wait.as_ref(),
            StartTarget::Command { wait, .. } => Some(wait),
        };
        let command = match request.target() {
            StartTarget::Shell { .. } => None,
            StartTarget::Command { command, .. } => Some(command.as_str().to_owned()),
        };
        let startup_match = match wait {
            Some(StartWait::Until {
                condition: ReturnCondition::Match(pattern),
                ..
            }) => Some(pattern.clone()),
            _ => None,
        };
        let dimensions = request.dimensions().unwrap_or(super::DEFAULT_DIMENSIONS);
        let engine = Grid::new(dimensions.columns(), dimensions.rows())
            .expect("a request's own Dimensions is already a valid grid size");

        let create_input = CreateInput {
            session_id: id,
            host_identity: host_identity.to_string(),
            shell: shell.to_string_lossy().into_owned(),
            cwd: request.cwd().as_str().to_owned(),
            command: command.clone(),
            timeout_ms: request.timeout(),
            backend: request.backend(),
            dimensions,
            persistence,
            now_ms: now.as_millis(),
        };
        let durable = DurableSession::create(capability, create_input, options, entropy, profile).await?;

        Ok(Self {
            lifecycle: Lifecycle::Starting,
            live_counted: false,
            start_failure: None,
            child_pid: None,
            child_token: None,
            tracker,
            output_active: false,
            boundary: BoundaryState::Idle,
            backend_detaching: false,
            durable,
            engine,
            dimensions,
            screen_available: true,
            shell_ready_seen: false,
            tmux_lifecycle_index: 0,
            recovered_start_identity: false,
            tmux_backend: None,
            tmux_capture: None,
            native_handle: None,
            input_quiesced: false,
            term: None,
            close_committed: false,
            close_gate: Default::default(),
            backend_started: false,
            child_released: false,
            command,
            command_start_cursor: None,
            startup_match,
            startup_match_seen: false,
            last_output_ms: now,
        })
    }

    /// `execution_scope.workspace_root` ([`DurableSession::load_recovery_execution_scope`]) has
    /// nowhere to land on `Session` either, for the same reason: [`DriveSeams`] and
    /// [`RecoverTmuxSeams`] both take `workspace_root` as a per-call parameter rather than a
    /// stored field. Its
    /// `RecoveredExecutionScope` is handed back to the caller alongside the `Session`, so
    /// whatever later drives this session has the workspace root and sandbox backend to supply
    /// the same way [`Session::init`]'s own caller supplies them for a fresh session.
    ///
    /// `std.fmt.parseInt(std.posix.pid_t, value, 10) catch null` becomes a
    /// `str::parse` into `i32` folded through [`ProcessId::new`], since a
    /// pid a store persisted as text is not guaranteed to still be positive
    /// by the time it is read back; `process_supervisor.ProcessInstanceToken.parse`
    /// becomes [`ProcessInstanceToken`]'s own `FromStr` impl.
    ///
    /// # Errors
    ///
    /// An [`InitRecoveredError`] naming whichever of the recovery execution
    /// scope's authority check or reconstructing the screen (for a failure
    /// `reconstructEngine`'s own fallback does not cover) failed.
    pub(crate) async fn init_recovered(
        tracker: Box<dyn WorkTracker>,
        mut durable: DurableSession,
        now: UnixMillis,
    ) -> Result<(Self, RecoveredExecutionScope), InitRecoveredError> {
        let execution_scope = durable.load_recovery_execution_scope().await?;

        let dimensions = durable.record().dimensions;
        let mut screen_available = true;
        let engine = match reconstruct_engine(&mut durable, now).await {
            Ok(engine) => engine,
            Err(
                ReconstructEngineError::Missing
                | ReconstructEngineError::Corrupt
                | ReconstructEngineError::UnsupportedSchema
                | ReconstructEngineError::RetentionEvicted
                | ReconstructEngineError::RawGap
                | ReconstructEngineError::ResizeUncheckpointed,
            ) => {
                screen_available = false;
                Grid::new(dimensions.columns(), dimensions.rows())?
            }
            Err(other) => return Err(other.into()),
        };

        let child_pid = durable
            .record()
            .pid
            .as_deref()
            .and_then(|value| value.parse::<i32>().ok())
            .and_then(ProcessId::new);
        let child_token = durable
            .record()
            .process_token
            .as_deref()
            .and_then(|value| value.parse::<ProcessInstanceToken>().ok());
        let term = durable.record().termination.and_then(|termination| match termination {
            PersistedTermination::Exited(code) => Some(ExitStatus::Code(code)),
            PersistedTermination::Signal(signal) => signal_from_raw(signal).map(ExitStatus::Signal),
        });
        let shell_ready_seen = durable.record().lifecycle == Lifecycle::Running;
        let lifecycle = durable.record().lifecycle;
        let command = durable.record().command.clone();
        let last_output_ms = UnixMillis::new(durable.record().updated_at_ms);

        Ok((
            Self {
                lifecycle,
                live_counted: false,
                start_failure: None,
                child_pid,
                child_token,
                tracker,
                output_active: false,
                boundary: BoundaryState::Idle,
                backend_detaching: false,
                durable,
                engine,
                dimensions,
                screen_available,
                shell_ready_seen,
                tmux_lifecycle_index: 0,
                recovered_start_identity: false,
                tmux_backend: None,
                tmux_capture: None,
                native_handle: None,
                input_quiesced: false,
                term,
                close_committed: false,
                close_gate: Default::default(),
                backend_started: false,
                child_released: false,
                command,
                command_start_cursor: None,
                startup_match: None,
                startup_match_seen: false,
                last_output_ms,
            },
            execution_scope,
        ))
    }

    /// # Errors
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors DurableSession::create's own seam split; see Session::init"
    )]
    pub(crate) async fn launch(
        &mut self,
        request: &StartRequest,
        durable_root: &str,
        transport_root: &str,
        running_executable: &dyn RunningExecutable,
        entropy: &dyn Entropy,
        target_os: TargetOs,
        seams: &TmuxBackendSeams<'_>,
        terminal_sessions: &dyn TerminalSessions,
    ) -> Result<(), LaunchError> {
        match request.backend() {
            Backend::Native => {
                self.launch_native(request, target_os, terminal_sessions).await?;
                Ok(())
            }
            Backend::Tmux => {
                self.launch_tmux(
                    request,
                    durable_root,
                    transport_root,
                    running_executable,
                    entropy,
                    target_os,
                    seams,
                )
                .await?;
                Ok(())
            }
        }
    }

    /// # Errors
    ///
    /// A [`LaunchTmuxError`] naming whichever step failed.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors DurableSession::create's own seam split; see Session::init"
    )]
    pub(crate) async fn launch_tmux(
        &mut self,
        request: &StartRequest,
        durable_root: &str,
        transport_root: &str,
        running_executable: &dyn RunningExecutable,
        entropy: &dyn Entropy,
        target_os: TargetOs,
        seams: &TmuxBackendSeams<'_>,
    ) -> Result<(), LaunchTmuxError> {
        let shell_path = ShellPath::new(self.durable.record().shell.as_str())?;
        let backend_identity = self.durable.record().backend_identity.clone();

        let invocation_spec = to_invocation_spec(&pinned_shell(request.shell(), shell_path));
        let mut invocation = shell_invocation::resolve(None, &invocation_spec, target_os)?;

        let executable = running_executable.path()?.to_string_lossy().into_owned();

        let paths = TmuxPaths::init(durable_root, transport_root, &backend_identity)?;

        let mut nonce_bytes = [0_u8; 16];
        entropy.fill(&mut nonce_bytes);
        let nonce = trogonai_harness_types::hex::encode(&nonce_bytes);

        let command_text = match request.target() {
            StartTarget::Command { command, .. } => Some(command.as_str().to_owned()),
            StartTarget::Shell { .. } => None,
        };
        let command_path = command_text.is_some().then(|| paths.command.clone());

        let shell_kind = ShellKind::of(invocation.path()).ok_or(InvocationError::UnsupportedShell)?;
        let bootstrap = shell_bootstrap::bootstrap_script(
            shell_kind,
            &executable,
            &paths.marker_socket,
            &nonce,
            command_path.as_deref(),
        );
        let source_command = shell_bootstrap::source_command(&paths.bootstrap);
        if command_text.is_some() {
            invocation.set_command(&source_command);
        }

        let config = LauncherConfig {
            argv: invocation.argv().to_vec(),
            cwd: request.cwd().as_str().to_owned(),
            control_path: paths.marker_socket.clone(),
            control_nonce: nonce,
            bootstrap_path: paths.bootstrap.clone(),
            bootstrap,
            command_path,
            command: command_text.clone(),
            interactive_source: command_text.is_none().then(|| source_command.clone()),
            tmux_socket: paths.socket.clone(),
            tmux_target: paths.target.clone(),
            lifecycle_path: paths.lifecycle.clone(),
            shell_identity_path: paths.shell_identity.clone(),
            manifest_ready_path: paths.manifest_ready.clone(),
            release_path: paths.release.clone(),
            command_release_path: paths.command_release.clone(),
        };

        let mut backend = TmuxBackend::start(
            seams,
            durable_root,
            transport_root,
            &backend_identity,
            &executable,
            self.dimensions,
            &config,
        )
        .await?;

        if let Err(error) = backend.begin_capture(seams).await {
            backend.kill_session(seams).await;
            backend.deinit(seams).await;
            return Err(error.into());
        }
        let capture = match backend.accept_capture(seams).await {
            Ok(capture) => capture,
            Err(error) => {
                backend.kill_session(seams).await;
                backend.deinit(seams).await;
                return Err(error.into());
            }
        };

        self.tmux_backend = Some(backend);
        self.tmux_capture = Some(capture);
        self.output_active = true;
        self.backend_started = true;

        maybe_delay_for_test(
            "TROGONAI_AGENT_TERMINAL_TEST_TMUX_PREPARED_RELEASE_DELAY_MS",
            seams.environment,
            seams.timer,
        )
        .await;

        let backend = self
            .tmux_backend
            .as_mut()
            .expect("just set above, and nothing between clears it");
        if let Err(error) = backend.release(seams).await {
            backend.kill_session(seams).await;
            return Err(error.into());
        }
        self.child_released = true;
        Ok(())
    }

    /// With that indirection gone, the `.command` arm of [`StartTarget`] is resolved by calling
    /// [`shell_invocation::Invocation::set_command`] with the caller's own command text
    /// directly, a plain `-c <command>` exec against the resolved shell.
    ///
    /// # Errors
    ///
    /// A [`LaunchNativeError`] naming whichever step failed.
    pub(crate) async fn launch_native(
        &mut self,
        request: &StartRequest,
        target_os: TargetOs,
        terminal_sessions: &dyn TerminalSessions,
    ) -> Result<(), LaunchNativeError> {
        let shell_path = ShellPath::new(self.durable.record().shell.as_str())?;
        let invocation_spec = to_invocation_spec(&pinned_shell(request.shell(), shell_path));
        let is_shell_target = matches!(request.target(), StartTarget::Shell { .. });
        let invocation = match request.target() {
            StartTarget::Command { command, .. } => {
                let environment = shell_invocation::shell_environment_for_spec(None, &invocation_spec, target_os)?;
                shell_invocation::terminal_command_invocation(&environment, command.as_str(), target_os)?
            }
            StartTarget::Shell { .. } => shell_invocation::resolve(None, &invocation_spec, target_os)?,
        };

        let (program, args) = invocation
            .argv()
            .split_first()
            .expect("a resolved invocation always names its own shell first");
        let mut command = HostCommand::new(program.clone());
        command.args = args.to_vec();
        command.cwd = Some(PathBuf::from(request.cwd().as_str()));
        AgentIdentity::TROGONAI.announce_to(&mut command);

        let size = TerminalSize::new(self.dimensions.rows(), self.dimensions.columns());
        let mut launch = TerminalLaunch::bare(command, size);
        if is_shell_target {
            launch = launch.shell_only();
        }
        let handle = terminal_sessions.open(launch).await?;

        self.native_handle = Some(ResidentTerminalHandle::new(handle));
        self.output_active = true;
        self.backend_started = true;
        self.child_released = true;
        Ok(())
    }

    /// See [`ReanchorTmuxScreenError::ScreenFactsUnavailable`] for the one case worth a second
    /// look before assuming this is wrong.
    ///
    /// `self.durable.record.raw_gap` becomes [`DurableSession::record`]'s
    /// own field, reachable read-only from here since `durable_session.rs`
    /// is not this file's to edit.
    async fn reanchor_tmux_screen(
        &mut self,
        capture: &ScreenCapture,
        seams: &mut RecoverTmuxSeams<'_>,
        now: UnixMillis,
    ) -> Result<(), ReanchorTmuxScreenError> {
        if self.durable.record().raw_gap.is_none() {
            self.durable.begin_raw_gap(now).await?;
        }
        if capture.dimensions.rows() != self.dimensions.rows()
            || capture.dimensions.columns() != self.dimensions.columns()
        {
            self.durable.check_resize_capacity(capture.dimensions)?;
            self.durable.resize(capture.dimensions, now, seams.profile).await?;
            self.engine
                .resize(capture.dimensions.columns(), capture.dimensions.rows())?;
        }
        self.dimensions = capture.dimensions;
        self.screen_available = false;
        if !capture.exact_modes_available {
            return Ok(());
        }
        Err(ReanchorTmuxScreenError::ScreenFactsUnavailable)
    }

    /// `self.durable.profile.process_provider.matchToken` becomes
    /// `seams.tmux.background_processes.match_token`: [`RecoverTmuxSeams`]
    /// carries the same [`TmuxBackendSeams`] every other tmux-backend call
    /// in this file already reaches through, rather than a seam of its own.
    pub(crate) async fn recover_tmux(
        &mut self,
        durable_root: &str,
        transport_root: &str,
        running_executable: &dyn RunningExecutable,
        seams: &mut RecoverTmuxSeams<'_>,
        now: UnixMillis,
    ) -> Result<bool, RecoverTmuxError> {
        let executable = running_executable.path()?.to_string_lossy().into_owned();
        let backend_identity = self.durable.record().backend_identity.clone();

        let backend =
            TmuxBackend::recover(seams.tmux, durable_root, transport_root, &backend_identity, &executable).await?;
        self.tmux_backend = Some(backend);

        let frames = self
            .tmux_backend
            .as_ref()
            .expect("just set above, and nothing between clears it")
            .lifecycle(seams.tmux)
            .await?;
        let terminal_present = tmux_terminal_frame(&frames).is_some();
        let pane_is_dead = self
            .tmux_backend
            .as_ref()
            .expect("just set above, and nothing between clears it")
            .pane_is_dead();
        if pane_is_dead && !terminal_present {
            return Err(TmuxCompletionUnavailableError.into());
        }

        if self.lifecycle == Lifecycle::Starting
            && let Some(raw_pid) = tmux_shell_pid(&frames)
        {
            let identity = self
                .tmux_backend
                .as_ref()
                .expect("just set above, and nothing between clears it")
                .shell_identity(seams.tmux)
                .await?;
            if u32::try_from(identity.pid).ok() != Some(raw_pid) {
                return Err(TmuxRecoveryReplacedError.into());
            }
            if !terminal_present {
                let pid_text = identity.pid.to_string();
                match seams
                    .tmux
                    .background_processes
                    .match_token(&pid_text, &identity.process_token)
                {
                    TokenMatch::Matched => {}
                    TokenMatch::Missing | TokenMatch::Mismatched => {
                        return Err(TmuxRecoveryReplacedError.into());
                    }
                    TokenMatch::Unavailable => {
                        return Err(TmuxRecoveryIdentityUnavailableError.into());
                    }
                }
            }
            self.child_pid = Some(ProcessId::new(identity.pid).ok_or(TmuxRecoveryReplacedError)?);
            self.child_token = Some(identity.process_token);
            self.recovered_start_identity = true;
        }

        let process_paused =
            should_pause_recovered_tmux_process(self.lifecycle, terminal_present, self.child_pid.is_some());
        if process_paused
            && !self
                .signal_native(seams.lineage, seams.tmux.background_processes, HostSignal::Stop)
                .await
        {
            return Err(TmuxChildIdentityUnavailableError.into());
        }

        let outcome = self
            .recover_tmux_after_pause(&frames, terminal_present, seams, now)
            .await;

        if process_paused {
            let _ = self
                .signal_native(seams.lineage, seams.tmux.background_processes, HostSignal::Continue)
                .await;
        }

        outcome
    }

    /// The remainder of [`Session::recover_tmux`] once the recorded child,
    /// if any, has been paused around the screen capture. Split out only so
    /// [`Session::recover_tmux`] can resume that child on every exit path,
    /// including this one's early returns, without repeating the resume
    /// call at each of them.
    async fn recover_tmux_after_pause(
        &mut self,
        frames: &[LifecycleFrame],
        terminal_present: bool,
        seams: &mut RecoverTmuxSeams<'_>,
        now: UnixMillis,
    ) -> Result<bool, RecoverTmuxError> {
        let capture = self
            .tmux_backend
            .as_ref()
            .expect("set by the caller before this runs")
            .capture_screen(seams.tmux)
            .await?;
        self.reanchor_tmux_screen(&capture, seams, now).await?;
        self.child_released = true;

        if terminal_present {
            let control_seams = ControlSeams {
                timer: seams.timer,
                clock: seams.clock,
                processes: seams.tmux.background_processes,
                profile: seams.profile,
                tmux: seams.tmux,
            };
            self.apply_recovered_tmux_frames(frames, &control_seams, now).await?;
            self.tmux_backend
                .as_ref()
                .expect("set by the caller before this runs")
                .cleanup_checked(seams.tmux)
                .await?;
            if let Some(backend) = self.tmux_backend.take() {
                backend.deinit(seams.tmux).await;
            }
            return Ok(false);
        }

        if self.lifecycle == Lifecycle::Running {
            self.tmux_lifecycle_index = tmux_startup_frame_count(frames);
        }
        self.tmux_backend
            .as_mut()
            .expect("set by the caller before this runs")
            .begin_capture(seams.tmux)
            .await?;
        let stream = self
            .tmux_backend
            .as_mut()
            .expect("set by the caller before this runs")
            .accept_capture(seams.tmux)
            .await?;
        self.tmux_capture = Some(stream);
        self.output_active = true;

        if self.lifecycle == Lifecycle::Starting && self.child_pid.is_none() {
            self.tmux_backend
                .as_ref()
                .expect("set by the caller before this runs")
                .release(seams.tmux)
                .await?;
            self.child_released = true;
        }

        self.backend_started = true;
        Ok(true)
    }

    pub(crate) fn mark_live(&mut self) {
        if !self.live_counted {
            self.live_counted = true;
            self.tracker.update(true);
        }
    }

    pub(crate) fn mark_not_live(&mut self) {
        if self.live_counted {
            self.live_counted = false;
            self.tracker.update(false);
        }
    }

    pub(crate) fn start_failure_code(&self) -> StructuredErrorCode {
        self.start_failure.unwrap_or(StructuredErrorCode::SessionLost)
    }

    /// A session may be recycled once it has finished one way or another and
    /// nothing is still counting it as live work.
    pub(crate) fn is_recyclable(&self) -> bool {
        matches!(self.lifecycle, Lifecycle::Exited | Lifecycle::Lost | Lifecycle::Closed) && !self.live_counted
    }

    /// `trogonai_harness_host::terminal_session::TerminalHandle::signal` reaches the same group
    /// through a different, not-yet-live seam (a handle only `launchNative` produces, and
    /// `launchNative` is still blocked on the pty seam this module's scaffolding waits on);
    /// `ProcessLineage` needs only the pid this method already tracks, so it is what
    /// `signal_native` uses today.
    pub(crate) fn signal_target(&self) -> Option<SignalTarget> {
        if !AllowedControls::during(self.lifecycle).allows(Action::Signal) {
            return None;
        }
        Some(SignalTarget {
            pid: self.child_pid?,
            token: self.child_token.clone()?,
        })
    }

    pub(crate) async fn signal_process(
        &self,
        lineage: &dyn ProcessLineage,
        processes: &dyn BackgroundProcesses,
        signal: Signal,
    ) -> bool {
        self.signal_native(lineage, processes, to_host_signal(signal)).await
    }

    pub(crate) async fn signal_native(
        &self,
        lineage: &dyn ProcessLineage,
        processes: &dyn BackgroundProcesses,
        signal: HostSignal,
    ) -> bool {
        let Some(target) = self.signal_target() else {
            return false;
        };
        if !matches_signal_target(processes, &target) {
            return false;
        }
        lineage.signal_group(target.pid, signal).await.is_ok()
    }

    pub(crate) async fn signal_terminal_processes(
        &self,
        lineage: &dyn ProcessLineage,
        processes: &dyn BackgroundProcesses,
        signal: Signal,
    ) -> Result<Option<bool>, ProcessIdentityUnavailable> {
        let Some(target) = self.signal_target() else {
            return Ok(None);
        };
        if !matches_signal_target(processes, &target) {
            return Ok(Some(false));
        }

        let mut descendants = ProcessTree::new();
        descendants
            .follow(lineage, target.pid)
            .await
            .map_err(|_| ProcessIdentityUnavailable)?;
        if !matches_signal_target(processes, &target) {
            return Ok(Some(false));
        }

        let shell_group = self
            .signal_verified_process_group(lineage, processes, &target, signal)
            .await;
        let preserved_group = ProcessGroupId::new(target.pid.get());
        let descendants_delivery = descendants
            .signal(lineage, to_host_signal(signal), preserved_group)
            .await;
        Ok(Some(terminal_signal_completed(descendants_delivery, shell_group)))
    }

    /// Signals `target`'s own process group, once `target` is confirmed to
    /// still name the run it did when it was captured.
    async fn signal_verified_process_group(
        &self,
        lineage: &dyn ProcessLineage,
        processes: &dyn BackgroundProcesses,
        target: &SignalTarget,
        signal: Signal,
    ) -> ProcessGroupDelivery {
        if !matches_signal_target(processes, target) {
            return if lineage.process_group_missing(target.pid).await {
                ProcessGroupDelivery::Missing
            } else {
                ProcessGroupDelivery::Failed
            };
        }
        match lineage.signal_group(target.pid, to_host_signal(signal)).await {
            Ok(()) => ProcessGroupDelivery::Delivered,
            Err(SignalError::Vanished) => ProcessGroupDelivery::Missing,
            Err(SignalError::Refused(_)) => ProcessGroupDelivery::Failed,
        }
    }

    pub(crate) async fn release_command_evaluation(&self, seams: &TmuxBackendSeams<'_>) -> bool {
        if self.lifecycle != Lifecycle::Running {
            return false;
        }
        let Some(backend) = self.tmux_backend.as_ref() else {
            return false;
        };
        backend.release_command(seams).await.is_ok()
    }

    /// `native_session/session/output.rs`, which owns this deferral, landed with no
    /// `close_liveness` method for exactly this reason; see that module's own doc comment.
    pub(crate) async fn shutdown(&self, lineage: &dyn ProcessLineage, processes: &dyn BackgroundProcesses) {
        let running = matches!(self.lifecycle, Lifecycle::Starting | Lifecycle::Running);
        if running {
            let _ = self.signal_process(lineage, processes, Signal::Kill).await;
        }
    }

    /// The polling loop `Session.waitFor` and [`Self::establish_startup_boundary`]
    /// both run, generalized over what it is waiting for.
    ///
    /// [`Self::wait_for`] cannot be built directly on this: its own condition,
    /// `matchConditionLocked`, asks `self.durable.contains`, which is async and takes `&mut
    /// self`, while `done` here is a synchronous `FnMut(&Self) -> bool`. `wait_for` is its own
    /// loop with the same shape instead.
    pub(crate) async fn drive_until(
        &mut self,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
        ceiling: Option<Duration>,
        mut done: impl FnMut(&Self) -> bool,
    ) -> DriveOutcome {
        let start = ceiling.map(|_| clock.elapsed());
        loop {
            if cancel.is_cancelled() {
                return DriveOutcome::Cancelled;
            }
            if done(self) {
                return DriveOutcome::Reached;
            }
            if let Some(ceiling) = ceiling
                && clock
                    .elapsed()
                    .saturating_sub(start.expect("start is set whenever ceiling is set"))
                    >= ceiling
            {
                return DriveOutcome::SafetyCeiling;
            }
            timer.sleep(WAIT_POLL).await;
        }
    }

    /// Nothing in this crate can yet advance `boundary` past `Requested` while that wait runs
    /// (that arrives with `Session::drive`'s output sub-future and the eventual
    /// `commit_startup_boundary`), so only the immediate `output_active` refusal below is
    /// exercised by a test today; the wait itself is `drive_until`'s own well-tested loop.
    pub(crate) async fn establish_startup_boundary(&mut self, clock: &dyn Clock, timer: &dyn Timer) -> bool {
        self.boundary = BoundaryState::Requested;
        if !self.output_active {
            self.boundary = BoundaryState::Idle;
            return false;
        }
        if self.tmux_backend.is_none() && self.native_handle.is_some() {
            let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
            self.commit_startup_boundary(now).await;
            self.boundary = BoundaryState::Reached;
            return self.output_active;
        }
        self.drive_until(clock, timer, &CancelToken::new(), None, |session| {
            session.boundary.is_done()
        })
        .await;
        self.output_active
    }

    async fn match_condition(&mut self, condition: &ReturnCondition, now: UnixMillis) -> Option<ReturnOutcome> {
        if let Some(term) = self.term {
            return outcome_from_term(term);
        }
        match condition {
            ReturnCondition::Started => (self.lifecycle == Lifecycle::Running).then_some(ReturnOutcome::Started),
            ReturnCondition::Exit => None,
            ReturnCondition::Quiet(quiet_ms) => {
                if self.lifecycle != Lifecycle::Running {
                    return None;
                }
                let quiet = Duration::from_millis(quiet_ms.get());
                now.since(self.last_output_ms)
                    .filter(|elapsed| *elapsed >= quiet)
                    .map(|_| ReturnOutcome::ConditionMet)
            }
            ReturnCondition::Match(pattern) => {
                if self.lifecycle != Lifecycle::Running {
                    return None;
                }
                if self.command.is_some() && self.startup_match.as_ref() == Some(pattern) {
                    return self.startup_match_seen.then_some(ReturnOutcome::ConditionMet);
                }
                let cursor = self.durable.available_cursor();
                let found = self
                    .durable
                    .contains(pattern.as_str().as_bytes(), cursor)
                    .await
                    .unwrap_or(false);
                found.then_some(ReturnOutcome::ConditionMet)
            }
        }
    }

    /// [`Self::drive_until`] cannot carry this loop: its `done` predicate is synchronous and
    /// takes `&Self`, while [`Self::match_condition`] is async and takes `&mut self` because
    /// [`DurableSession::contains`] is.
    pub(crate) async fn wait_for(
        &mut self,
        clock: &dyn Clock,
        timer: &dyn Timer,
        cancel: &CancelToken,
        ceiling: Duration,
        condition: &ReturnCondition,
    ) -> Result<ReturnOutcome, SessionLost> {
        let start = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        loop {
            if cancel.is_cancelled() {
                return Ok(ReturnOutcome::Cancelled);
            }
            let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
            let outcome = self.match_condition(condition, now).await;
            let lost = self.lifecycle == Lifecycle::Lost;
            if let Some(outcome) = outcome {
                return Ok(outcome);
            }
            if lost {
                return Err(SessionLost);
            }
            if now.since(start).is_some_and(|elapsed| elapsed >= ceiling) {
                return Ok(ReturnOutcome::SafetyCeiling);
            }
            timer.sleep(WAIT_POLL).await;
        }
    }

    pub(crate) async fn persist_lost(&mut self, now: UnixMillis) {
        if self.close_committed {
            self.lifecycle = Lifecycle::Lost;
            if self.start_failure.is_none() {
                self.start_failure = Some(StructuredErrorCode::SessionLost);
            }
            return;
        }
        let _ = self.durable.persist_lost(now).await;
        self.lifecycle = Lifecycle::Lost;
        if self.start_failure.is_none() {
            self.start_failure = Some(StructuredErrorCode::SessionLost);
        }
    }

    pub(crate) async fn commit_startup_boundary(&mut self, now: UnixMillis) {
        if self.command.is_some() {
            self.command_start_cursor = Some(self.durable.output_cursor());
            self.startup_match_seen = false;
        }
        self.last_output_ms = now;
    }

    pub(crate) async fn checkpoint(
        &mut self,
        applied_cursor: RawCursor,
        now: UnixMillis,
        profile: &dyn ProfileCapacity,
    ) -> Result<(), SessionCheckpointError> {
        if applied_cursor != self.durable.output_cursor() {
            return Err(SessionCheckpointError::InvalidCheckpoint);
        }
        let payload = self.engine.checkpoint_payload()?;
        let payload_len = u32::try_from(payload.len())
            .ok()
            .and_then(NonZeroU32::new)
            .ok_or(SessionCheckpointError::InvalidPayloadLength(payload.len()))?;
        let envelope = CheckpointEnvelope::new(
            NonZeroU16::new(CHECKPOINT_SCHEMA_REVISION).expect("the engine checkpoint schema revision is not zero"),
            applied_cursor,
            payload_len,
            CheckpointChecksum::of(&payload),
        )?;
        self.durable.store_checkpoint(envelope, &payload, now, profile).await?;
        Ok(())
    }

    pub(crate) fn facts_locked(&self, authorization: &Authorization) -> SessionFacts {
        projected_facts(self.durable.facts(), authorization)
    }

    pub(crate) fn start_result(&self, outcome: ReturnOutcome, authorization: &Authorization) -> StartResult {
        StartResult {
            session: self.facts_locked(authorization),
            outcome,
        }
    }

    pub(crate) fn wait_result(&self, outcome: ReturnOutcome, authorization: &Authorization) -> WaitResult {
        WaitResult {
            session: self.facts_locked(authorization),
            outcome,
        }
    }

    pub(crate) fn session_id(&self) -> SessionId {
        self.durable.facts().session_id
    }

    /// The session's persisted record.
    ///
    /// Exists so a registry holding a `Session` behind `Rc<Mutex<Session>>` can read facts,
    /// authorize a claim, or otherwise reach the record without `durable` becoming a public
    /// field of `Session` itself. Also backs this type's `ResidentDurable` implementation,
    /// which delegates straight to this and [`Session::durable_mut`].
    pub(crate) fn durable(&self) -> &DurableSession {
        &self.durable
    }

    /// The session's persisted record, mutably.
    ///
    /// See [`Session::durable`]; the mutable half a caller needs to drive a
    /// close or a wait through `DurableSession` directly rather than through
    /// a `Session` method that does not exist yet.
    pub(crate) fn durable_mut(&mut self) -> &mut DurableSession {
        &mut self.durable
    }

    /// Whether a launch already handed the backend's release marker to the
    /// shell.
    ///
    /// This is not the same condition as `backend_started`, which this field's own doc comment
    /// (on the field itself, above) says a caller must keep distinct: a launch can start the
    /// backend and then fail its final `release()` call, leaving `backend_started` set while
    /// this stays `false`.
    pub(crate) fn child_released(&self) -> bool {
        self.child_released
    }

    /// Consumes this `Session` and hands back its owned [`DurableSession`].
    ///
    /// Everything else this `Session` owns, including `engine`, `tracker`, `tmux_backend`,
    /// `tmux_capture`, `native_handle`, and every other field, drops on its own once the rest
    /// of `self` does, the same passive release [`Self::deinit`]'s own doc comment already
    /// gives for `self.engine` and `self.durable` on the ordinary teardown path. A launch that
    /// reaches this rollback has not gotten far enough to start a backend or spawn a child
    /// (`child_released` only ever becomes an issue before either exists), so there is nothing
    /// live left to close the way [`Self::deinit`] closes a running session.
    pub(crate) fn into_durable(self) -> DurableSession {
        self.durable
    }

    /// `Session::drive`'s output sub-future is the caller once it exists, once per chunk of
    /// bytes it reads off the live backend.
    pub(crate) async fn append_output(&mut self, bytes: &[u8], now: UnixMillis, profile: &dyn ProfileCapacity) {
        if self.durable.append(bytes, now, profile).await.is_err() {
            self.persist_lost(now).await;
            return;
        }

        let mut checkpoint_cursor = None;
        let mut replies = Vec::new();
        if self.screen_available {
            let feed_mode = match self.durable.facts().backend {
                Backend::Tmux => FeedMode::TmuxLive,
                Backend::Native => FeedMode::NativeLive,
            };
            match self.engine.feed_mode(bytes, feed_mode) {
                Ok(result) => {
                    replies = result.replies;
                    checkpoint_cursor = self.durable.checkpoint_due_cursor();
                }
                Err(_) => self.screen_available = false,
            }
        }

        self.last_output_ms = now;

        if !self.startup_match_seen
            && let Some(pattern) = self.startup_match.clone()
        {
            let eligible = self.command.is_none() || self.command_start_cursor.is_some();
            if eligible {
                let anchor = self
                    .command_start_cursor
                    .unwrap_or_else(|| self.durable.available_cursor());
                self.startup_match_seen = self
                    .durable
                    .contains(pattern.as_str().as_bytes(), anchor)
                    .await
                    .unwrap_or(false);
            }
        }

        if !self.input_quiesced
            && let Some(handle) = &self.native_handle
        {
            for reply in &replies {
                if handle.write(reply.bytes.as_bytes()).await.is_err() {
                    return;
                }
            }
        }

        if let Some(cursor) = checkpoint_cursor
            && self.screen_available
        {
            let _ = self.checkpoint(cursor, now, profile).await;
        }
    }

    /// Bundles what this needs beyond `self` into [`ControlSeams`];
    /// `Session::drive`'s control sub-future is the caller once it exists.
    pub(crate) async fn handle_control(&mut self, frame: ControlFrame, seams: &ControlSeams<'_>, now: UnixMillis) {
        if self.close_committed && !matches!(frame.kind, ControlKind::CommandExited | ControlKind::CommandSignal) {
            return;
        }
        match frame.kind {
            ControlKind::Prepared => {}
            ControlKind::ShellReady => {
                if self.command.is_none() {
                    if self.tmux_backend.is_none() && !self.establish_startup_boundary(seams.clock, seams.timer).await {
                        self.fail_closed(StructuredErrorCode::SessionLost, now).await;
                        return;
                    }
                    self.publish_started(frame.value, seams.processes, now).await;
                } else if self.lifecycle != Lifecycle::Starting || self.shell_ready_seen {
                    self.lifecycle = Lifecycle::Lost;
                    self.start_failure = Some(StructuredErrorCode::SessionLost);
                } else {
                    self.shell_ready_seen = true;
                }
            }
            ControlKind::CommandStarted => {
                let valid = self.command.is_some() && self.lifecycle == Lifecycle::Starting && self.shell_ready_seen;
                if !valid {
                    self.fail_closed(StructuredErrorCode::SessionLost, now).await;
                    return;
                }
                if !self.establish_startup_boundary(seams.clock, seams.timer).await {
                    self.fail_closed(StructuredErrorCode::SessionLost, now).await;
                    return;
                }
                self.publish_started(frame.value, seams.processes, now).await;
                if self.tmux_backend.is_some() && !self.release_command_evaluation(seams.tmux).await {
                    self.fail_closed(StructuredErrorCode::SessionLost, now).await;
                }
            }
            ControlKind::CommandExited => {
                self.set_term(ExitStatus::Code(frame.value as i32), now, seams.profile)
                    .await;
            }
            ControlKind::CommandSignal => {
                let Some(signal) = signal_from_raw(frame.value) else {
                    self.mark_lost(now).await;
                    return;
                };
                self.set_term(ExitStatus::Signal(signal), now, seams.profile).await;
            }
            ControlKind::StartupFailed => {
                let failure = match frame.value {
                    1 => StartupFailure::ShellUnavailable,
                    2 => StartupFailure::ProfileFailed,
                    3 => StartupFailure::ControlFailed,
                    _ => {
                        self.mark_lost(now).await;
                        return;
                    }
                };
                let code = match failure {
                    StartupFailure::ShellUnavailable => StructuredErrorCode::ShellUnavailable,
                    StartupFailure::ProfileFailed | StartupFailure::ControlFailed => StructuredErrorCode::StartupFailed,
                };
                self.fail_closed(code, now).await;
            }
            ControlKind::InvalidTerm => {
                self.mark_lost(now).await;
            }
        }
    }

    pub(crate) async fn publish_started(&mut self, raw_pid: u32, processes: &dyn BackgroundProcesses, now: UnixMillis) {
        let Some(pid) = i32::try_from(raw_pid).ok().and_then(ProcessId::new) else {
            self.fail_closed(StructuredErrorCode::SessionLost, now).await;
            return;
        };
        let pid_text = pid.get().to_string();
        let recovered_token = if self.recovered_start_identity && self.child_pid == Some(pid) {
            self.child_token.clone()
        } else {
            None
        };
        let Some(token) = recovered_token.or_else(|| processes.capture_token(&pid_text).ok()) else {
            self.fail_closed(StructuredErrorCode::ProcessIdentityUnavailable, now)
                .await;
            return;
        };
        let rejected =
            self.lifecycle != Lifecycle::Starting || (self.child_pid.is_some() && !self.recovered_start_identity);
        let started = if rejected {
            false
        } else {
            self.durable.mark_started(pid_text, &token, now).await.is_ok()
        };
        if started {
            self.child_pid = Some(pid);
            self.child_token = Some(token);
            self.recovered_start_identity = false;
            self.lifecycle = self
                .lifecycle
                .after(LifecycleEvent::ChildStarted)
                .unwrap_or(Lifecycle::Lost);
        } else {
            self.persist_lost(now).await;
        }
    }

    pub(crate) async fn set_term(&mut self, term: ExitStatus, now: UnixMillis, profile: &dyn ProfileCapacity) {
        if self.lifecycle == Lifecycle::Running && self.screen_available {
            let cursor = self.durable.output_cursor();
            let _ = self.checkpoint(cursor, now, profile).await;
        }
        if self.close_committed {
            self.term = Some(term);
            self.lifecycle = Lifecycle::Closed;
            return;
        }
        if self.lifecycle != Lifecycle::Running {
            if self.lifecycle == Lifecycle::Starting {
                self.persist_lost(now).await;
                self.start_failure = Some(StructuredErrorCode::StartupFailed);
            }
            return;
        }
        let persisted = match term {
            ExitStatus::Code(code) => PersistedTermination::Exited(code),
            ExitStatus::Signal(signal) => PersistedTermination::Signal(u32::try_from(signal).unwrap_or(0)),
        };
        if self.durable.persist_termination(persisted, now).await.is_err() {
            self.persist_lost(now).await;
            return;
        }
        self.term = Some(term);
        if self.lifecycle != Lifecycle::Closed {
            self.lifecycle = self
                .lifecycle
                .after(LifecycleEvent::ChildExited)
                .unwrap_or(Lifecycle::Lost);
        }
    }

    pub(crate) async fn fail_closed(&mut self, code: StructuredErrorCode, now: UnixMillis) {
        if matches!(self.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
            self.persist_lost(now).await;
            self.start_failure = Some(code);
        }
    }

    pub(crate) async fn mark_lost(&mut self, now: UnixMillis) {
        if matches!(self.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
            self.persist_lost(now).await;
        }
    }

    pub(crate) async fn apply_recovered_tmux_frames(
        &mut self,
        frames: &[LifecycleFrame],
        seams: &ControlSeams<'_>,
        now: UnixMillis,
    ) -> Result<(), InvalidTmuxLifecycleError> {
        let [first, rest @ ..] = frames else {
            return Err(InvalidTmuxLifecycleError);
        };
        if first.kind != LifecycleKind::Prepared {
            return Err(InvalidTmuxLifecycleError);
        }
        for frame in rest {
            if self.lifecycle == Lifecycle::Running && !frame.kind.is_terminal() {
                continue;
            }
            match frame.kind {
                LifecycleKind::Prepared => return Err(InvalidTmuxLifecycleError),
                LifecycleKind::ShellReady => {
                    if self.command.is_none() {
                        self.publish_started(frame.value, seams.processes, now).await;
                    } else {
                        self.shell_ready_seen = true;
                    }
                }
                LifecycleKind::CommandStarted => {
                    if self.command.is_none() || !self.shell_ready_seen {
                        return Err(InvalidTmuxLifecycleError);
                    }
                    self.command_start_cursor = Some(self.durable.output_cursor());
                    self.publish_started(frame.value, seams.processes, now).await;
                }
                LifecycleKind::CommandExited => {
                    self.set_term(ExitStatus::Code(frame.value as i32), now, seams.profile)
                        .await;
                }
                LifecycleKind::CommandSignal => {
                    let signal = signal_from_raw(frame.value).ok_or(InvalidTmuxLifecycleError)?;
                    self.set_term(ExitStatus::Signal(signal), now, seams.profile).await;
                }
                LifecycleKind::StartupFailed => {
                    self.handle_control(
                        ControlFrame {
                            kind: translate_lifecycle_kind(frame.kind),
                            value: frame.value,
                        },
                        seams,
                        now,
                    )
                    .await;
                }
                LifecycleKind::InvalidTerm => self.mark_lost(now).await,
            }
        }
        Ok(())
    }

    /// Closing `tmux_capture`'s stream is dropping it: [`PrivateConnection`] has no separate
    /// close call, and dropping is what ends the connection.
    pub(crate) async fn stop_tmux_recovery_handles(&mut self, tmux: &TmuxBackendSeams<'_>) {
        if let Some(backend) = self.tmux_backend.as_mut() {
            backend.stop_capture(tmux).await;
        }
        self.tmux_capture = None;
        self.output_active = false;
    }

    /// `self.durable.profile.process_provider` has nothing to port here:
    /// [`TmuxBackendSeams`] already carries `background_processes`, so
    /// [`crate::tmux_session::Backend::cleanup_checked`] reads it from the
    /// bundle this takes rather than reaching through `self.durable`, the
    /// way every other tmux-backend call in this file already does.
    pub(crate) async fn cleanup_definitive_tmux_recovery_attempt(
        &mut self,
        tmux: &TmuxBackendSeams<'_>,
    ) -> Result<(), CleanupOwnedNamespaceWithEvidenceError> {
        debug_assert!(
            !self.backend_started,
            "a definitive tmux recovery cleanup only ever runs before a backend is handed to drive"
        );
        self.stop_tmux_recovery_handles(tmux).await;
        let Some(backend) = self.tmux_backend.as_ref() else {
            return Ok(());
        };
        if let Err(error) = backend.cleanup_checked(tmux).await {
            if let Some(backend) = self.tmux_backend.take() {
                backend.deinit_retaining_owned_namespace(tmux).await;
            }
            return Err(error);
        }
        if let Some(backend) = self.tmux_backend.take() {
            backend.deinit(tmux).await;
        }
        Ok(())
    }

    pub(crate) async fn abort_start(
        &mut self,
        lineage: &dyn ProcessLineage,
        processes: &dyn BackgroundProcesses,
        tmux: &TmuxBackendSeams<'_>,
    ) {
        if let Some(handle) = &self.native_handle {
            handle.close(Duration::ZERO).await;
        }
        self.deinit(lineage, processes, tmux).await;
    }

    /// Ends the terminal of a start that failed, so the process it launched
    /// does not outlive the failure the caller is about to report.
    pub(crate) async fn end_failed_start(&mut self) {
        if let Some(handle) = &self.native_handle {
            handle.close(Duration::ZERO).await;
        }
        self.finalize_backend();
    }

    /// So a session evicted from a full table to make room for a new one reaches here still
    /// holding its terminal, and this closes it. There is no thread to join once
    /// `backend_started` is unset, the same reasoning [`Self::stop_tmux_recovery_handles`]
    /// gives for `output_thread`. Closing `tmux_capture` becomes dropping it.
    pub(crate) async fn deinit(
        &mut self,
        lineage: &dyn ProcessLineage,
        processes: &dyn BackgroundProcesses,
        tmux: &TmuxBackendSeams<'_>,
    ) {
        self.shutdown(lineage, processes).await;
        if self.backend_started {
            self.finalize_backend();
        } else {
            if let Some(handle) = self.native_handle.take() {
                handle.close(Duration::ZERO).await;
            }
            self.tmux_capture = None;
        }
        if let Some(mut backend) = self.tmux_backend.take() {
            if !self.close_committed {
                backend.kill_session(tmux).await;
            }
            backend.deinit(tmux).await;
        }
        self.mark_not_live();
    }

    /// Its final `self.deinitUnlaunched()` call has nothing to port, the
    /// same reasoning [`Self::deinit`]'s doc comment gives.
    pub(crate) async fn deinit_recovery_attempt(&mut self, tmux: &TmuxBackendSeams<'_>) {
        debug_assert!(
            !self.backend_started,
            "a recovery attempt is only torn down before a backend is handed to drive"
        );
        self.stop_tmux_recovery_handles(tmux).await;
        if let Some(backend) = self.tmux_backend.take() {
            backend.deinit_retaining_owned_namespace(tmux).await;
        }
        self.mark_not_live();
    }

    /// Its final `self.deinitUnlaunched()` call has nothing to port either, the same reasoning
    /// [`Self::deinit`]'s doc comment gives.
    pub(crate) async fn deinit_recovered_registry_attempt(&mut self, tmux: &TmuxBackendSeams<'_>) {
        if !self.backend_started {
            self.deinit_recovery_attempt(tmux).await;
            return;
        }
        self.backend_detaching = true;
        if let Some(backend) = self.tmux_backend.as_mut() {
            backend.stop_capture(tmux).await;
        }
        self.tmux_capture = None;
        self.backend_started = false;
        if let Some(backend) = self.tmux_backend.take() {
            backend.deinit_retaining_owned_namespace(tmux).await;
        }
        self.mark_not_live();
    }

    /// Its `backend_done.waitUncancelable`/ `control_thread.join` have nothing to port either,
    /// the same reasoning [`Self::stop_tmux_recovery_handles`] gives for `output_thread`'s
    /// join.
    pub(crate) fn finalize_backend(&mut self) {
        if !self.backend_started {
            return;
        }
        self.backend_started = false;
        self.durable.release_completed_handles();
    }

    pub(crate) fn native_owner_handle(&self) -> Option<Arc<dyn TerminalHandle>> {
        self.native_handle.as_ref().map(|handle| Arc::clone(&handle.control))
    }

    /// Records a native session lost because the process that started it is
    /// gone, before its terminal is ended, so an exit seen while it is being
    /// ended cannot be recorded in place of the loss. Answers whether this is
    /// a native session at all: a tmux one outlives the process by design.
    pub(crate) async fn begin_owner_departure(&mut self, now: UnixMillis) -> bool {
        if self.native_handle.is_none() {
            return false;
        }
        self.input_quiesced = true;
        self.mark_lost(now).await;
        true
    }

    /// Gives up what a session whose owner departed still holds, once its
    /// terminal has been ended.
    pub(crate) fn finish_owner_departure(&mut self) {
        self.finalize_backend();
        self.mark_not_live();
    }

    pub(crate) async fn finish_owner_shutdown(&mut self, now: UnixMillis, tmux: &TmuxBackendSeams<'_>) {
        self.input_quiesced = true;
        if self.native_handle.is_some() {
            self.mark_lost(now).await;
            self.finalize_backend();
            self.mark_not_live();
        } else {
            self.deinit_recovered_registry_attempt(tmux).await;
        }
    }

    /// Runs a session for as long as it has a tmux backend to run: the tmux
    /// capture's output relay, the tmux lifecycle history's control frames,
    /// and the native backend's own lifecycle events, all at once.
    ///
    /// The output sub-future below returns at once when there is no tmux capture to read,
    /// matching `outputMain`'s early return for a session with neither descriptor.
    pub(crate) async fn drive(session: Rc<Mutex<Session>>, seams: DriveSeams<'_>) {
        let DriveSeams {
            timer,
            clock,
            processes,
            profile,
            tmux,
            environment,
            lineage,
        } = seams;

        let stop_output = Rc::new(Cell::new(false));
        let (done_tx, done_rx) = oneshot::channel();

        let output = drive_output(&session, clock, profile, &stop_output, done_tx);

        let control_future = drive_tmux_control(
            &session,
            timer,
            clock,
            processes,
            profile,
            tmux,
            environment,
            &stop_output,
            done_rx,
        );

        let native_control = backend_events::drive_native_control(&session, timer, clock, processes, profile, tmux);

        let timeout = drive_timeout(&session, timer, clock, processes, lineage);

        join4(output, control_future, native_control, timeout).await;
    }

    /// Builds a `Session` directly from a chosen session id, lifecycle
    /// state, and `live_counted` flag, without running [`Self::init`] or
    /// [`Self::init_recovered`].
    ///
    /// Test-only: lets a caller outside this module, such as
    /// `native_session::registry`'s `SupportedRegistry` tests, exercise
    /// something that only needs [`Self::is_recyclable`]'s two inputs
    /// (`lifecycle` and `live_counted`) plus a session id, without paying
    /// for a real durable session on disk. `durable` is not optional, so
    /// this still builds one: the lightest `DurableSession::create` will
    /// accept, a memory-backed capability and a human grant, neither of
    /// which `is_recyclable` or the session id accessor reads. Mirrors
    /// `Backend::for_tests` in `tmux_session::backend`. Every other field
    /// gets the same default the private `session` test helper below this
    /// module's own `mod tests` uses.
    #[cfg(test)]
    pub(crate) fn for_tests(session_id: SessionId, lifecycle: Lifecycle, live_counted: bool) -> Self {
        struct NoopTrackerForTests;

        impl WorkTracker for NoopTrackerForTests {
            fn update(&self, _live: bool) {}
        }

        struct AlwaysAdmitsForTests;

        impl ProfileCapacity for AlwaysAdmitsForTests {
            fn ensure_profile_capacity<'a>(
                &'a self,
                _session_id: &'a SessionId,
                _additional_bytes: u64,
            ) -> Pin<Box<dyn Future<Output = Result<(), StoreError>> + Send + 'a>> {
                Box::pin(async { Ok(()) })
            }
        }

        struct FixedEntropyForTests(u8);

        impl Entropy for FixedEntropyForTests {
            fn fill(&self, bytes: &mut [u8]) {
                bytes.fill(self.0);
            }
        }

        let capability = {
            let root = MemoryPrivateDir::new();
            futures_executor::block_on(SessionChildCapability::init(
                Arc::clone(&root) as Arc<dyn PrivateDirHandle>,
                "/home/p/.trogonai-agent/sessions/s1",
                Mode::Writable,
            ))
            .expect("a private directory is one trogonai will keep state in")
        };

        let principal = Principal {
            profile_user: AuthorityText::new("p").expect("well-formed text"),
            durable_session_id: session_id.clone(),
            workspace_root: AuthorityText::new("/workspace").expect("well-formed text"),
            cwd: AuthorityText::new("/workspace").expect("well-formed text"),
            transport_role: TransportRole::Interactive,
            backend: crate::shell::Backend::Native,
            lifetime: TerminalLifetime::Session,
        };
        let grant = AuthorityGrant::new(
            principal,
            ActorRole::Human,
            AllowedControls::full(),
            AuthorityGeneration::first(),
            Vec::new(),
        )
        .expect("a well-formed grant");

        let create_input = CreateInput {
            session_id: session_id.clone(),
            host_identity: "host-1".to_string(),
            shell: "/bin/sh".to_string(),
            cwd: "/workspace".to_string(),
            command: None,
            timeout_ms: None,
            backend: crate::shell::Backend::Native,
            dimensions: Dimensions::new(24, 80).expect("a well-formed size"),
            persistence: StartPersistence::new(grant, HolderProof::new([7u8; 32]).expect("nonzero")),
            now_ms: 0,
        };

        let durable = futures_executor::block_on(DurableSession::create(
            capability,
            create_input,
            Options::default(),
            &FixedEntropyForTests(0xab),
            &AlwaysAdmitsForTests,
        ))
        .expect("a well-formed session starts");

        Self {
            lifecycle,
            live_counted,
            start_failure: None,
            child_pid: None,
            child_token: None,
            tracker: Box::new(NoopTrackerForTests),
            output_active: false,
            boundary: BoundaryState::Idle,
            backend_detaching: false,
            durable,
            engine: Grid::new(5, 2).expect("a small grid"),
            dimensions: Dimensions::new(2, 5).expect("a small terminal"),
            screen_available: true,
            shell_ready_seen: false,
            tmux_lifecycle_index: 0,
            recovered_start_identity: false,
            tmux_backend: None,
            tmux_capture: None,
            native_handle: None,
            input_quiesced: false,
            term: None,
            close_committed: false,
            close_gate: Default::default(),
            backend_started: false,
            child_released: false,
            command: None,
            command_start_cursor: None,
            startup_match: None,
            startup_match_seen: false,
            last_output_ms: UnixMillis::new(0),
        }
    }
}

/// Lets a resident owner (e.g. `ProfileStore`) reach [`Session`]'s persisted
/// record without knowing it is holding a `Session` rather than a bare
/// [`DurableSession`]; delegates to the inherent [`Session::durable`] and
/// [`Session::durable_mut`] this type already exposes.
impl ResidentDurable for Session {
    fn durable(&self) -> &DurableSession {
        self.durable()
    }

    fn durable_mut(&mut self) -> &mut DurableSession {
        self.durable_mut()
    }
}

/// Locks `session` to append one relayed chunk of output through
/// [`Session::append_output`].
///
/// A free function rather than inlining this at each of
/// [`drive_output`]'s two call sites: both build the same call the same way,
/// and both take the session lock the same way every other lock site in
/// [`Session::drive`] takes it, so a shared call site is the only one that
/// has to be checked for that.
async fn append_relayed_output(
    session: &Rc<Mutex<Session>>,
    clock: &dyn Clock,
    profile: &dyn ProfileCapacity,
    bytes: &[u8],
) {
    let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
    let mut guard = session.lock().await;
    guard.append_output(bytes, now, profile).await;
}

/// [`Session::drive`]'s output relay sub-future.
///
/// Whether a tmux recovery has to stop the recorded child while it reads the
/// session's screen back.
///
/// A child whose terminal is still attached keeps writing whatever it likes and the capture is
/// taken from tmux's own buffer, so only a session whose terminal is gone is worth stopping;
/// and only one that has yet to finish starting, because a running session's screen is allowed
/// to move under a reader.
const fn should_pause_recovered_tmux_process(
    lifecycle: Lifecycle,
    terminal_present: bool,
    child_pid_present: bool,
) -> bool {
    matches!(lifecycle, Lifecycle::Starting) && !terminal_present && child_pid_present
}

/// Stops a session that has run longer than it was allowed to.
///
/// Its `timeout_done` reset event, which `shutdown`, `setTerm` and `markLost` all set, goes the
/// same way: each of those three leaves the session's lifecycle terminal, which this checks
/// once per poll, and dropping the drive future is what cancels the wait.
async fn drive_timeout(
    session: &Rc<Mutex<Session>>,
    timer: &dyn Timer,
    clock: &dyn Clock,
    processes: &dyn BackgroundProcesses,
    lineage: &dyn ProcessLineage,
) {
    if session.lock().await.durable.timeout_ms().is_none() {
        return;
    }

    let poll = Duration::from_millis(u64::try_from(super::CONTROL_POLL_MS).unwrap_or(50));

    loop {
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        let deadline = {
            let guard = session.lock().await;
            if !matches!(guard.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
                return;
            }
            guard.durable.timeout_at_ms()
        };
        let remaining = deadline.map_or(poll, |deadline| {
            let remaining = deadline.saturating_sub(now.as_millis());
            if remaining <= 0 {
                Duration::ZERO
            } else {
                poll.min(Duration::from_millis(remaining.unsigned_abs()))
            }
        });
        if remaining.is_zero() && deadline.is_some() {
            break;
        }
        timer.sleep(remaining).await;
    }

    let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
    let mut guard = session.lock().await;
    if !matches!(guard.lifecycle, Lifecycle::Starting | Lifecycle::Running) {
        return;
    }
    let _ = guard.durable.mark_timed_out(now).await;
    if !guard.signal_process(lineage, processes, Signal::Kill).await {
        guard.mark_lost(now).await;
    }
}

/// Returns at once, without ever sending on `done`... no: it always sends on
/// `done`, even when there was never a capture to read, since
/// [`drive_tmux_control`] waits on it unconditionally.
async fn drive_output(
    session: &Rc<Mutex<Session>>,
    clock: &dyn Clock,
    profile: &dyn ProfileCapacity,
    stop_output: &Rc<Cell<bool>>,
    done: oneshot::Sender<()>,
) {
    let Some(mut connection) = session.lock().await.tmux_capture.take() else {
        let _ = done.send(());
        return;
    };

    let poll = Duration::from_millis(u64::try_from(super::CONTROL_POLL_MS).unwrap_or(50));

    'relay: loop {
        if stop_output.get() {
            break;
        }

        let boundary_requested = session.lock().await.boundary == BoundaryState::Requested;
        if boundary_requested {
            loop {
                match connection.receive(Duration::ZERO).await {
                    Ok(Received::Bytes(bytes)) if !bytes.is_empty() => {
                        append_relayed_output(session, clock, profile, &bytes).await;
                    }
                    Ok(Received::Closed) | Err(_) => break 'relay,
                    Ok(Received::Bytes(_) | Received::TimedOut) => break,
                }
            }
            let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
            let mut guard = session.lock().await;
            guard.commit_startup_boundary(now).await;
            guard.boundary = BoundaryState::Reached;
            drop(guard);
            continue;
        }

        match connection.receive(poll).await {
            Ok(Received::Bytes(bytes)) => {
                if !bytes.is_empty() {
                    append_relayed_output(session, clock, profile, &bytes).await;
                }
            }
            Ok(Received::TimedOut) => {}
            Ok(Received::Closed) | Err(_) => break,
        }
    }

    drop(connection);

    let mut guard = session.lock().await;
    guard.output_active = false;
    if guard.boundary == BoundaryState::Requested {
        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        guard.commit_startup_boundary(now).await;
        guard.boundary = BoundaryState::Reached;
    }
    drop(guard);
    let _ = done.send(());
}

/// The first call takes `rx`'s receiver out and actually awaits it; every
/// later call finds `None` and returns at once.
async fn wait_output_done(rx: &mut Option<oneshot::Receiver<()>>) {
    if let Some(receiver) = rx.take() {
        let _ = receiver.await;
    }
}

/// The [`ControlKind`] one [`LifecycleKind`] frame becomes.
///
/// The two enums carry the same seven cases with the same discriminants, kept as distinct types
/// the way [`ControlKind`]'s own doc comment explains; this is the translation between them,
/// not a divergence.
const fn translate_lifecycle_kind(kind: LifecycleKind) -> ControlKind {
    match kind {
        LifecycleKind::Prepared => ControlKind::Prepared,
        LifecycleKind::ShellReady => ControlKind::ShellReady,
        LifecycleKind::CommandStarted => ControlKind::CommandStarted,
        LifecycleKind::CommandExited => ControlKind::CommandExited,
        LifecycleKind::CommandSignal => ControlKind::CommandSignal,
        LifecycleKind::StartupFailed => ControlKind::StartupFailed,
        LifecycleKind::InvalidTerm => ControlKind::InvalidTerm,
    }
}

/// [`Session::drive`]'s tmux control sub-future.
///
/// `backend.stopCapture()` plus closing `session.tmux_capture` becomes just
/// `backend.stop_capture(tmux)`: closing the capture connection itself is [`drive_output`]'s
/// own job now that it owns that connection outright (see [`Session::drive`]'s doc for why), so
/// by the time this reaches either point that would have closed it, it is already `None`.
#[expect(
    clippy::too_many_arguments,
    reason = "one bundle per seam group, matching every other drive sub-future's own argument list; a struct here would only rename this same list"
)]
async fn drive_tmux_control(
    session: &Rc<Mutex<Session>>,
    timer: &dyn Timer,
    clock: &dyn Clock,
    processes: &dyn BackgroundProcesses,
    profile: &dyn ProfileCapacity,
    tmux: &TmuxBackendSeams<'_>,
    environment: &dyn Environment,
    stop_output: &Rc<Cell<bool>>,
    done: oneshot::Receiver<()>,
) {
    if session.lock().await.tmux_backend.is_none() {
        return;
    }

    let control_seams = ControlSeams {
        timer,
        clock,
        processes,
        profile,
        tmux,
    };
    let mut done = Some(done);
    let mut terminal_seen = false;

    while !terminal_seen {
        if session.lock().await.backend_detaching {
            break;
        }

        let now = UnixMillis::from_system_time(clock.now()).unwrap_or(UnixMillis::new(0));
        let mut guard = session.lock().await;
        if guard.tmux_backend.is_none() {
            guard.mark_lost(now).await;
            break;
        }

        let frames = match guard
            .tmux_backend
            .as_ref()
            .expect("checked just above")
            .lifecycle(tmux)
            .await
        {
            Ok(frames) => frames,
            Err(_) => {
                drop(guard);
                timer.sleep(WAIT_POLL).await;
                continue;
            }
        };

        if guard.tmux_lifecycle_index > frames.len() {
            guard.mark_lost(now).await;
            break;
        }

        while guard.tmux_lifecycle_index < frames.len() {
            let frame = frames[guard.tmux_lifecycle_index];
            guard.tmux_lifecycle_index += 1;
            let control = ControlFrame {
                kind: translate_lifecycle_kind(frame.kind),
                value: frame.value,
            };
            terminal_seen = frame.kind.is_terminal();
            if terminal_seen {
                stop_output.set(true);
                if let Some(backend) = guard.tmux_backend.as_mut() {
                    backend.stop_capture(tmux).await;
                }
                wait_output_done(&mut done).await;
            } else if control.kind == ControlKind::ShellReady {
                maybe_delay_for_test(
                    "TROGONAI_AGENT_TERMINAL_TEST_TMUX_SHELL_READY_HOST_DELAY_MS",
                    environment,
                    timer,
                )
                .await;
            }
            guard.handle_control(control, &control_seams, now).await;
            if terminal_seen {
                break;
            }
        }

        drop(guard);
        if !terminal_seen {
            timer.sleep(WAIT_POLL).await;
        }
    }

    {
        let mut guard = session.lock().await;
        if let Some(backend) = guard.tmux_backend.as_mut() {
            backend.stop_capture(tmux).await;
        }
    }
    wait_output_done(&mut done).await;

    maybe_delay_for_test(
        "TROGONAI_AGENT_TERMINAL_TEST_BACKEND_CLEANUP_DELAY_MS",
        environment,
        timer,
    )
    .await;

    {
        let mut guard = session.lock().await;
        let should_kill = !guard.close_committed && !guard.backend_detaching;
        if should_kill && let Some(backend) = guard.tmux_backend.as_mut() {
            backend.kill_session(tmux).await;
        }
    }

    session.lock().await.mark_not_live();
}

fn signal_from_raw(value: u32) -> Option<i32> {
    if value == 0 || value > 255 {
        None
    } else {
        i32::try_from(value).ok()
    }
}

/// The [`trogonai_harness_host::process_lineage::Signal`] a [`Signal`] is sent as.
const fn to_host_signal(signal: Signal) -> HostSignal {
    match signal {
        Signal::Hangup => HostSignal::Hangup,
        Signal::Interrupt => HostSignal::Interrupt,
        Signal::Quit => HostSignal::Quit,
        Signal::Terminate => HostSignal::Terminate,
        Signal::Kill => HostSignal::Kill,
    }
}

mod actions;
mod backend_events;
mod output;

#[cfg(test)]
mod tests;
