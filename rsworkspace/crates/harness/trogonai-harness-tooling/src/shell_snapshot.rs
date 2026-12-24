//! The one captured login-shell state a process shares between its commands.
//!
//! A generation is never edited. When the startup files change, or somebody
//! asks for a reload, the owner is marked dirty, the approval epoch moves on,
//! and the next command that wants a snapshot starts a new capture. Commands
//! already holding a lease keep the generation they were given.
//!
//! Only one capture runs at a time. A command that arrives while one is running
//! waits for it, and stops waiting when it is cancelled or its own deadline
//! passes, without stopping the capture: the next command still wants it.
//!
//! The epoch is what keeps an approval honest. A command approved before the
//! startup files changed was approved for a shell that no longer exists, so it
//! is refused rather than run in the new one.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::thread;
use std::time::Duration;

use futures_util::StreamExt;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{
    AgentIdentity, CancelToken, Clock, Entropy, ExitStatus, Pipeline, PipelineEvent, PipelineEvents, PipelineSpawn,
    PipelineStream, ProcessError, trace_log,
};
use trogonai_harness_permissions::command_effect::TargetOs;
use trogonai_harness_permissions::shell_snapshot::{
    CapturedShellState, CommandStartMarker, DecodeError, NONCE_BYTES, SnapshotNonce, SnapshotShell, capture_invocation,
};

use crate::direct_run::{RunDeadline, now_ms};

mod constants;
pub use constants::{CAPTURE_TIMEOUT, MAX_CAPTURE_BYTES, MAX_NOTICE_BYTES};
use constants::{INSTALLED, TRACE_SCOPE, WAIT_TICK};

/// Which startup files an approval was given against.
///
/// Every change to the startup files, and every reload, moves it on, so an
/// approval carries the epoch it was given under and is refused under any
/// other.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ApprovalEpoch(u64);

impl ApprovalEpoch {
    /// The epoch every process starts in.
    pub const FIRST: Self = Self(0);

    fn next(self) -> Self {
        Self(self.0.saturating_add(1))
    }

    /// The epoch as a number, for a trace line.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// What a command's approval says about the startup files it was given for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StartupApproval {
    /// The command does not run a person's startup files, or nothing in this
    /// process captures them, so there is nothing to be bound to.
    #[default]
    Unbound,
    /// The command was approved while the startup files were at this epoch.
    Epoch(ApprovalEpoch),
}

/// Which capture a generation came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GenerationId(u64);

impl GenerationId {
    /// The id as a number, for a trace line.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// Why the owner wants a new capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DirtyReason {
    /// A startup file appeared, disappeared or changed.
    StartupFilesChanged,
    /// The person asked for the shell to be read again.
    UserReload,
    /// The agent asked for the shell to be read again.
    AgentReload,
}

impl DirtyReason {
    /// The reason as a trace line names it.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::StartupFilesChanged => "startup_files_changed",
            Self::UserReload => "user_reload",
            Self::AgentReload => "agent_reload",
        }
    }
}

/// Why a capture produced no generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptureFailure {
    /// The shell is not one a capture knows how to read.
    UnsupportedShell,
    /// The shell could not be started.
    SpawnFailed,
    /// The shell did not finish in time.
    TimedOut,
    /// The shell printed more than a capture keeps.
    TooLarge,
    /// The shell ended before printing all of its state.
    Incomplete,
    /// A command could not be started from the captured state.
    ReplayFailed,
}

impl CaptureFailure {
    /// What the failure means, for the notice a person is shown.
    #[must_use]
    pub const fn description(self) -> &'static str {
        match self {
            Self::UnsupportedShell => "the login shell is not bash or zsh",
            Self::SpawnFailed => "the login shell could not start",
            Self::TimedOut => "the login shell did not finish within 10 s",
            Self::TooLarge => "the captured state exceeded 8 MiB",
            Self::Incomplete => "the login shell exited before reporting its state",
            Self::ReplayFailed => "the captured state could not be restored",
        }
    }
}

/// The one line that tells a person their startup files run for every
/// command again, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartupNotice(String);

impl StartupNotice {
    fn after(failure: CaptureFailure) -> Self {
        let mut text = format!(
            "shell snapshot unavailable ({}); startup files run for every command",
            failure.description()
        );
        if text.len() > MAX_NOTICE_BYTES {
            text.truncate(trogonai_harness_text::boundary::backward_boundary(
                &text,
                MAX_NOTICE_BYTES,
            ));
        }
        Self(text)
    }

    /// The notice's text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StartupNotice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// What a startup file looked like when it was last looked at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileStamp {
    /// Which file it is on its device.
    pub inode: u64,
    /// How long it is.
    pub size: u64,
    /// When its content last changed, in nanoseconds since the epoch.
    pub modified_ns: i128,
    /// When its metadata last changed, in nanoseconds since the epoch.
    pub changed_ns: i128,
}

/// Reads what a file looks like without reading the file.
pub trait StartupFileStamps: Send + Sync {
    /// What `path` looks like, or nothing when there is no file there.
    fn stamp(&self, path: &Path) -> Option<FileStamp>;
}

/// The startup files a shell reads, as they were at one moment.
///
/// A file that is missing counts as much as one that is present, so a startup
/// file somebody creates after the capture is a change too.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartupFingerprint(Vec<Option<FileStamp>>);

impl StartupFingerprint {
    /// `self`, followed by whatever `extended` saw past it.
    ///
    /// The files a moved `ZDOTDIR` holds are only known after the capture, but the files
    /// watched before it keep the stamps taken before it, so an edit made while it ran still
    /// counts.
    fn extended_by(self, extended: Self) -> Self {
        if extended.0.len() <= self.0.len() {
            return self;
        }
        let mut stamps = self.0;
        stamps.extend_from_slice(&extended.0[stamps.len()..]);
        Self(stamps)
    }
}

/// Where a person's startup files are looked for, as this process found it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StartupDirectories {
    home: Option<PathBuf>,
    inherited_zdotdir: Option<PathBuf>,
}

impl StartupDirectories {
    /// Startup files under `home`, and under `zdotdir` for zsh when one is set.
    #[must_use]
    pub fn new(home: Option<PathBuf>, inherited_zdotdir: Option<PathBuf>) -> Self {
        Self {
            home: home.filter(|path| !path.as_os_str().is_empty()),
            inherited_zdotdir: inherited_zdotdir.filter(|path| !path.as_os_str().is_empty()),
        }
    }

    fn fingerprint(
        &self,
        stamps: &dyn StartupFileStamps,
        shell: &Path,
        moved_zdotdir: Option<&Path>,
    ) -> StartupFingerprint {
        let Some(kind) = SnapshotShell::of(shell) else {
            return StartupFingerprint::default();
        };
        let directories: Vec<&Path> = if kind.reads_zdotdir() {
            [self.inherited_zdotdir.as_deref(), self.home.as_deref(), moved_zdotdir]
                .into_iter()
                .flatten()
                .collect()
        } else {
            self.home.as_deref().into_iter().collect()
        };
        let mut seen: Vec<&Path> = Vec::new();
        let mut files: Vec<PathBuf> = kind.system_startup_files().iter().map(PathBuf::from).collect();
        for directory in directories {
            if seen.contains(&directory) {
                continue;
            }
            seen.push(directory);
            files.extend(kind.user_startup_files().iter().map(|name| directory.join(name)));
        }
        StartupFingerprint(files.iter().map(|path| stamps.stamp(path)).collect())
    }
}

/// What a capture is asked to capture.
#[derive(Debug, Clone, Copy)]
pub struct CaptureRequest<'a> {
    /// The login shell.
    pub shell: &'a Path,
    /// Where it starts.
    pub cwd: &'a str,
}

/// Runs a login shell once and reads back what its startup files left.
///
/// Called on a thread of the owner's own, never on a command's, because a
/// capture outlives any one command that is waiting for it.
pub trait StartupCapture: Send + Sync {
    /// The state `request`'s shell is in once its startup files have run.
    ///
    /// # Errors
    ///
    /// Returns [`CaptureFailure`] when there is no state to keep.
    fn capture(&self, request: &CaptureRequest<'_>) -> Result<CapturedShellState, CaptureFailure>;
}

/// One immutable captured state.
#[derive(Debug)]
pub struct Generation {
    id: GenerationId,
    epoch: ApprovalEpoch,
    shell: PathBuf,
    state: CapturedShellState,
    fingerprint: StartupFingerprint,
}

impl Generation {
    /// Which capture it came from.
    #[must_use]
    pub const fn id(&self) -> GenerationId {
        self.id
    }

    /// The approval epoch it was captured in.
    #[must_use]
    pub const fn epoch(&self) -> ApprovalEpoch {
        self.epoch
    }

    /// The shell it was captured from.
    #[must_use]
    pub fn shell(&self) -> &Path {
        &self.shell
    }

    /// What the capture recorded.
    #[must_use]
    pub const fn state(&self) -> &CapturedShellState {
        &self.state
    }
}

/// A command's hold on one generation, for as long as the command runs.
#[derive(Debug, Clone)]
pub struct Lease {
    generation: Arc<Generation>,
}

impl Lease {
    /// The generation held.
    #[must_use]
    pub fn generation(&self) -> &Generation {
        &self.generation
    }
}

/// What a command that wants a snapshot gets.
#[derive(Debug)]
pub enum Acquired {
    /// A generation to replay.
    Snapshot(Lease),
    /// No snapshot: the command reads every startup file itself, as before.
    FullStartup,
}

/// Why a command stopped waiting for a capture.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AcquireError {
    /// The command was cancelled while it waited.
    #[error("the command was cancelled while the shell snapshot was captured")]
    Cancelled,
    /// The command's own deadline passed while it waited.
    #[error("the command's deadline passed while the shell snapshot was captured")]
    TimedOut,
}

/// What ends a command's wait for a capture.
#[derive(Clone, Copy)]
pub struct WaitControl<'a> {
    /// The command's cancellation.
    pub cancel: &'a CancelToken,
    /// The command's deadline.
    pub deadline: RunDeadline,
    /// What the deadline is measured against.
    pub clock: &'a dyn Clock,
}

impl fmt::Debug for WaitControl<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WaitControl")
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
enum Phase {
    Empty,
    Capturing,
    Ready(Arc<Generation>),
    Failed {
        shell: PathBuf,
        fingerprint: StartupFingerprint,
    },
}

#[derive(Debug, Default)]
struct Notice {
    text: Option<StartupNotice>,
    for_person: bool,
    for_result: bool,
}

#[derive(Debug)]
struct OwnerState {
    phase: Phase,
    dirty: bool,
    dirty_reason: Option<DirtyReason>,
    epoch: ApprovalEpoch,
    next_id: u64,
    captures_finished: u64,
    notice: Notice,
    grants: HashMap<String, ApprovalEpoch>,
    capture_thread: Option<thread::JoinHandle<()>>,
}

struct Shared {
    state: Mutex<OwnerState>,
    waiters: Mutex<Vec<Waker>>,
    capture: Arc<dyn StartupCapture>,
    stamps: Arc<dyn StartupFileStamps>,
    entropy: Arc<dyn Entropy>,
    directories: StartupDirectories,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, OwnerState> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn wake_all(&self) {
        let waiters = std::mem::take(&mut *self.waiters.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for waker in waiters {
            waker.wake();
        }
    }
}

/// The process's shell snapshot owner.
#[derive(Clone)]
pub struct ShellSnapshots {
    shared: Arc<Shared>,
}

impl fmt::Debug for ShellSnapshots {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellSnapshots").finish_non_exhaustive()
    }
}

enum Decision {
    Lease(Arc<Generation>),
    FullStartup,
    Wait(u64),
}

impl ShellSnapshots {
    /// An owner that captures with `capture`, watches startup files under
    /// `directories` with `stamps`, and draws command start markers from
    /// `entropy`.
    #[must_use]
    pub fn new(
        capture: Arc<dyn StartupCapture>,
        stamps: Arc<dyn StartupFileStamps>,
        entropy: Arc<dyn Entropy>,
        directories: StartupDirectories,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(OwnerState {
                    phase: Phase::Empty,
                    dirty: false,
                    dirty_reason: None,
                    epoch: ApprovalEpoch::FIRST,
                    next_id: 1,
                    captures_finished: 0,
                    notice: Notice::default(),
                    grants: HashMap::new(),
                    capture_thread: None,
                }),
                waiters: Mutex::new(Vec::new()),
                capture,
                stamps,
                entropy,
                directories,
            }),
        }
    }

    /// A lease on a ready generation, a wait for the one capture, or word
    /// that the command has to read its startup files itself.
    ///
    /// # Errors
    ///
    /// Returns [`AcquireError`] when the command is cancelled or outlives its
    /// deadline while a capture runs. The capture keeps running.
    pub async fn acquire(&self, shell: &Path, cwd: &str, wait: WaitControl<'_>) -> Result<Acquired, AcquireError> {
        loop {
            let decision = self.decide(shell, cwd);
            match decision {
                Decision::Lease(generation) => return Ok(Acquired::Snapshot(Lease { generation })),
                Decision::FullStartup => return Ok(Acquired::FullStartup),
                Decision::Wait(finished) => {
                    CaptureWait {
                        owner: self,
                        finished,
                        wait,
                    }
                    .await?;
                }
            }
        }
    }

    fn decide(&self, shell: &Path, cwd: &str) -> Decision {
        let mut state = self.shared.lock();
        self.note_changes(&mut state, Some(shell));
        match &state.phase {
            Phase::Capturing => return Decision::Wait(state.captures_finished),
            Phase::Ready(generation) if !state.dirty => {
                return Decision::Lease(Arc::clone(generation));
            }
            Phase::Failed { .. } if !state.dirty => return Decision::FullStartup,
            Phase::Ready(_) | Phase::Failed { .. } | Phase::Empty => {}
        }
        match self.start_capture(&mut state, shell, cwd) {
            Ok(()) => Decision::Wait(state.captures_finished),
            Err(()) => {
                let fingerprint = self
                    .shared
                    .directories
                    .fingerprint(self.shared.stamps.as_ref(), shell, None);
                record_failure(&mut state, shell, fingerprint, CaptureFailure::SpawnFailed);
                Decision::FullStartup
            }
        }
    }

    fn note_changes(&self, state: &mut OwnerState, shell: Option<&Path>) {
        if state.dirty {
            return;
        }
        let changed = match &state.phase {
            Phase::Ready(generation) => {
                let now = self.shared.directories.fingerprint(
                    self.shared.stamps.as_ref(),
                    &generation.shell,
                    generation.state.moved_zdotdir(),
                );
                shell.is_some_and(|shell| shell != generation.shell) || now != generation.fingerprint
            }
            Phase::Failed {
                shell: failed,
                fingerprint,
            } => {
                let now = self
                    .shared
                    .directories
                    .fingerprint(self.shared.stamps.as_ref(), failed, None);
                shell.is_some_and(|shell| shell != failed) || now != *fingerprint
            }
            Phase::Empty | Phase::Capturing => false,
        };
        if changed {
            mark_dirty(state, DirtyReason::StartupFilesChanged);
        }
    }

    fn start_capture(&self, state: &mut OwnerState, shell: &Path, cwd: &str) -> Result<(), ()> {
        if let Some(previous) = state.capture_thread.take() {
            let _ = previous.join();
        }
        let epoch = state.epoch;
        let fingerprint = self
            .shared
            .directories
            .fingerprint(self.shared.stamps.as_ref(), shell, None);
        let shared = Arc::clone(&self.shared);
        let shell = shell.to_path_buf();
        let cwd = cwd.to_owned();
        let spawned = thread::Builder::new()
            .name("trogonai-shell-snapshot".to_owned())
            .spawn(move || run_capture(&shared, &shell, &cwd, epoch, fingerprint));
        let handle = spawned.map_err(|_| ())?;
        state.capture_thread = Some(handle);
        state.phase = Phase::Capturing;
        state.dirty = false;
        Ok(())
    }

    /// A marker for one replayed command to announce its start with, that
    /// nothing else knows.
    #[must_use]
    pub fn start_marker(&self) -> CommandStartMarker {
        let mut raw = [0u8; NONCE_BYTES];
        self.shared.entropy.fill(&mut raw);
        CommandStartMarker::new(&SnapshotNonce::from_bytes(raw))
    }

    /// Asks for a new capture before the next command, and moves the approval
    /// epoch on. Asking again before that capture starts changes nothing.
    pub fn mark_dirty(&self, reason: DirtyReason) {
        mark_dirty(&mut self.shared.lock(), reason);
    }

    /// Gives up on `lease`'s generation after a command could not be started
    /// from it, so commands read their startup files themselves until those
    /// files change.
    pub fn mark_replay_failed(&self, lease: &Lease) {
        let mut state = self.shared.lock();
        let active = matches!(&state.phase, Phase::Ready(generation) if Arc::ptr_eq(generation, &lease.generation));
        if !active {
            return;
        }
        record_failure(
            &mut state,
            &lease.generation.shell,
            lease.generation.fingerprint.clone(),
            CaptureFailure::ReplayFailed,
        );
    }

    /// Why the owner last asked for a new capture.
    #[must_use]
    pub fn dirty_reason(&self) -> Option<DirtyReason> {
        self.shared.lock().dirty_reason
    }

    /// The epoch an approval given now is given under.
    #[must_use]
    pub fn approval_epoch(&self) -> ApprovalEpoch {
        self.shared.lock().epoch
    }

    /// Moves the epoch on when the startup files changed since the last
    /// capture, so an approval about to be given is given for the files as
    /// they are now.
    pub fn check_startup_files(&self) {
        let mut state = self.shared.lock();
        self.note_changes(&mut state, None);
    }

    /// Records that a remembered approval for `target` was given now.
    pub fn record_shell_grant(&self, target: &str) {
        let mut state = self.shared.lock();
        let epoch = state.epoch;
        state.grants.insert(target.to_owned(), epoch);
    }

    /// Whether a remembered approval for `target` was given under the current
    /// epoch. One this process never recorded counts as given before the
    /// first capture.
    #[must_use]
    pub fn shell_grant_current(&self, target: &str) -> bool {
        let state = self.shared.lock();
        state.grants.get(target).copied().unwrap_or(ApprovalEpoch::FIRST) == state.epoch
    }

    /// Whether `command` has to be looked at by a person or a reviewer
    /// whatever else says it is routine: either it names something the
    /// startup files defined, or a capture failed and nobody knows what they
    /// defined.
    #[must_use]
    pub fn requires_review(&self, command: &str) -> bool {
        let state = self.shared.lock();
        match &state.phase {
            Phase::Ready(generation) => generation.state.names().defines_any_word(command),
            Phase::Failed { .. } => true,
            Phase::Empty | Phase::Capturing => false,
        }
    }

    /// Whether the runtime fell back after a failed capture, and so cannot tell which
    /// names the startup files define.
    #[must_use]
    pub fn startup_names_unknown(&self) -> bool {
        matches!(self.shared.lock().phase, Phase::Failed { .. })
    }

    /// The fallback notice, once, for whatever a person is looking at.
    #[must_use]
    pub fn take_person_notice(&self) -> Option<StartupNotice> {
        let mut state = self.shared.lock();
        if !state.notice.for_person {
            return None;
        }
        state.notice.for_person = false;
        state.notice.text.clone()
    }

    /// The fallback notice, once, for the next tool result.
    #[must_use]
    pub fn take_result_notice(&self) -> Option<StartupNotice> {
        let mut state = self.shared.lock();
        if !state.notice.for_result {
            return None;
        }
        state.notice.for_result = false;
        state.notice.text.clone()
    }

    fn register(&self, waker: &Waker) {
        let mut waiters = self
            .shared
            .waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !waiters.iter().any(|known| known.will_wake(waker)) {
            waiters.push(waker.clone());
        }
    }

    fn captures_finished(&self) -> u64 {
        self.shared.lock().captures_finished
    }
}

fn mark_dirty(state: &mut OwnerState, reason: DirtyReason) {
    if state.dirty {
        return;
    }
    state.dirty = true;
    state.epoch = state.epoch.next();
    state.dirty_reason = Some(reason);
}

fn record_failure(state: &mut OwnerState, shell: &Path, fingerprint: StartupFingerprint, failure: CaptureFailure) {
    state.phase = Phase::Failed {
        shell: shell.to_path_buf(),
        fingerprint,
    };
    state.notice = Notice {
        text: Some(StartupNotice::after(failure)),
        for_person: true,
        for_result: true,
    };
}

fn run_capture(shared: &Arc<Shared>, shell: &Path, cwd: &str, epoch: ApprovalEpoch, fingerprint: StartupFingerprint) {
    let (sender, receiver) = mpsc::sync_channel(1);
    let capture = Arc::clone(&shared.capture);
    let request_shell = shell.to_path_buf();
    let request_cwd = cwd.to_owned();
    let worker = thread::Builder::new()
        .name("trogonai-shell-capture".to_owned())
        .spawn(move || {
            let outcome = capture.capture(&CaptureRequest {
                shell: &request_shell,
                cwd: &request_cwd,
            });
            let _ = sender.send(outcome);
        });
    let outcome = match worker {
        Ok(worker) => {
            let outcome = loop {
                match receiver.recv_timeout(WAIT_TICK) {
                    Ok(outcome) => break outcome,
                    Err(mpsc::RecvTimeoutError::Timeout) => shared.wake_all(),
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        break Err(CaptureFailure::Incomplete);
                    }
                }
            };
            let _ = worker.join();
            outcome
        }
        Err(_) => Err(CaptureFailure::SpawnFailed),
    };

    {
        let mut state = shared.lock();
        match outcome {
            Ok(captured) => {
                let id = GenerationId(state.next_id);
                state.next_id += 1;
                let fingerprint = match captured.moved_zdotdir() {
                    Some(moved) => fingerprint.extended_by(shared.directories.fingerprint(
                        shared.stamps.as_ref(),
                        shell,
                        Some(moved),
                    )),
                    None => fingerprint,
                };
                state.phase = Phase::Ready(Arc::new(Generation {
                    id,
                    epoch,
                    shell: shell.to_path_buf(),
                    state: captured,
                    fingerprint,
                }));
                state.notice.for_person = false;
                state.notice.for_result = false;
            }
            Err(failure) => record_failure(&mut state, shell, fingerprint, failure),
        }
        state.captures_finished += 1;
    }
    shared.wake_all();
}

struct CaptureWait<'a> {
    owner: &'a ShellSnapshots,
    finished: u64,
    wait: WaitControl<'a>,
}

impl Future for CaptureWait<'_> {
    type Output = Result<(), AcquireError>;

    fn poll(self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Self::Output> {
        self.owner.register(context.waker());
        if self.owner.captures_finished() != self.finished {
            return Poll::Ready(Ok(()));
        }
        if self.wait.cancel.is_cancelled() {
            return Poll::Ready(Err(AcquireError::Cancelled));
        }
        if self.wait.deadline.expired_at(now_ms(self.wait.clock)) {
            return Poll::Ready(Err(AcquireError::TimedOut));
        }
        Poll::Pending
    }
}

/// A capture that runs the login shell exactly the way a user-profile command
/// starts it, with the capture script as the command.
pub struct ShellCapture {
    spawn: Arc<dyn PipelineSpawn>,
    entropy: Arc<dyn Entropy>,
    clock: Arc<dyn Clock>,
    tracer: Arc<Tracer>,
    target_os: TargetOs,
    timeout: Duration,
    max_bytes: usize,
}

impl fmt::Debug for ShellCapture {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellCapture")
            .field("target_os", &self.target_os)
            .finish_non_exhaustive()
    }
}

impl ShellCapture {
    /// A capture that starts shells with `spawn`, draws nonces from
    /// `entropy`, and holds each shell to its deadline by `clock`.
    #[must_use]
    pub fn new(
        spawn: Arc<dyn PipelineSpawn>,
        entropy: Arc<dyn Entropy>,
        clock: Arc<dyn Clock>,
        target_os: TargetOs,
    ) -> Self {
        Self {
            spawn,
            entropy,
            clock,
            tracer: Arc::new(Tracer::disabled()),
            target_os,
            timeout: CAPTURE_TIMEOUT,
            max_bytes: MAX_CAPTURE_BYTES,
        }
    }

    /// The same capture, held to other limits.
    #[must_use]
    pub const fn limited_to(mut self, timeout: Duration, max_bytes: usize) -> Self {
        self.timeout = timeout;
        self.max_bytes = max_bytes;
        self
    }

    /// The same capture, recording how far each capture got in `tracer`.
    ///
    /// A shell killed partway through its startup files leaves nothing else
    /// behind to say where it stopped.
    #[must_use]
    pub fn traced_by(mut self, tracer: Arc<Tracer>) -> Self {
        self.tracer = tracer;
        self
    }

    async fn read(&self, request: &CaptureRequest<'_>) -> Result<CapturedShellState, CaptureFailure> {
        let Some(shell) = SnapshotShell::of(request.shell) else {
            trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "shell snapshot capture refused shell=unsupported"
            );
            return Err(CaptureFailure::UnsupportedShell);
        };
        let trace = CaptureTrace::begin(&self.tracer, shell);
        let mut raw = [0u8; NONCE_BYTES];
        self.entropy.fill(&mut raw);
        let nonce = SnapshotNonce::from_bytes(raw);
        let invocation =
            capture_invocation(request.shell, &nonce, self.target_os).map_err(|_| CaptureFailure::UnsupportedShell)?;
        let mut argv = invocation.argv().iter();
        let program = argv.next().ok_or(CaptureFailure::SpawnFailed)?;
        let mut stage = trogonai_harness_host::Command::new(program.clone());
        stage.args = argv.cloned().collect();
        stage.cwd = Some(request.cwd.into());
        AgentIdentity::TROGONAI.announce_to(&mut stage);
        let stop = CancelToken::new();
        let started = self.clock.elapsed();
        let pipeline = Pipeline::of(vec![stage])
            .within(self.timeout)
            .stopped_by(stop.clone())
            .killed_by(stop.clone())
            .fed_with(Vec::new());
        let mut events = match self.spawn.start(pipeline).await {
            Ok(events) => events,
            Err(error) => {
                trace.spawn_failed(&error);
                return Err(CaptureFailure::SpawnFailed);
            }
        };
        trace.spawned();
        let end = end_marker(&nonce);
        let mut payload = Vec::new();
        let mut stderr_bytes = 0usize;
        let (read_end, exit) = loop {
            let Some(event) = events.next().await else {
                break (ReadEnd::StdoutClosed, Some(ShellExit::Unreported));
            };
            match event {
                Ok(PipelineEvent::Wrote {
                    stream: PipelineStream::Stdout,
                    bytes,
                    ..
                }) => {
                    if payload.is_empty() && !bytes.is_empty() {
                        trace.first_output(PipelineStream::Stdout, bytes.len());
                    }
                    let searched_from = payload.len().saturating_sub(end.len());
                    payload.extend_from_slice(&bytes);
                    if payload.len() > self.max_bytes {
                        break (ReadEnd::TooLarge, None);
                    }
                    if payload[searched_from..]
                        .windows(end.len())
                        .any(|window| window == end.as_slice())
                    {
                        break (ReadEnd::Complete, None);
                    }
                }
                Ok(PipelineEvent::Wrote {
                    stream: PipelineStream::Stderr,
                    bytes,
                    ..
                }) => {
                    if stderr_bytes == 0 && !bytes.is_empty() {
                        trace.first_output(PipelineStream::Stderr, bytes.len());
                    }
                    stderr_bytes += bytes.len();
                }
                Ok(PipelineEvent::Ended { status, .. }) => {
                    break (ReadEnd::StdoutClosed, Some(ShellExit::Ended(status)));
                }
                Err(error) => {
                    let end = match error {
                        ProcessError::Timeout(_) => ReadEnd::TimedOut,
                        _ => ReadEnd::Interrupted,
                    };
                    break (end, Some(ShellExit::Failed(ProcessFailure::of(&error))));
                }
            }
        };
        trace.read_ended(read_end, payload.len(), stderr_bytes);
        let exit = match exit {
            Some(exit) => exit,
            None => {
                trace.stopping();
                stop.cancel();
                let (exit, settled_stderr_bytes) = settle(&mut events, &trace, stderr_bytes).await;
                if settled_stderr_bytes != stderr_bytes {
                    trace.settled(settled_stderr_bytes);
                }
                exit
            }
        };
        trace.exited(exit);
        drop(events);
        read_end.outcome()?;
        if self.clock.elapsed().saturating_sub(started) >= self.timeout {
            trace.overran();
            return Err(CaptureFailure::TimedOut);
        }
        match CapturedShellState::decode(&payload, &nonce) {
            Ok(state) => {
                trace.parsed(&state);
                Ok(state)
            }
            Err(error) => {
                trace.rejected(error);
                Err(CaptureFailure::Incomplete)
            }
        }
    }
}

/// Reads a stopped capture's events to their end, for how its shell ended.
///
/// Stdout and stderr are read by separate threads, so what the shell printed
/// to stderr before its payload can still be queued when the end marker is
/// seen. Returns the stderr total including what was still queued.
async fn settle(events: &mut PipelineEvents, trace: &CaptureTrace<'_>, mut stderr_bytes: usize) -> (ShellExit, usize) {
    let mut exit = ShellExit::Unreported;
    while let Some(event) = events.next().await {
        match event {
            Ok(PipelineEvent::Wrote {
                stream: PipelineStream::Stderr,
                bytes,
                ..
            }) => {
                if stderr_bytes == 0 && !bytes.is_empty() {
                    trace.first_output(PipelineStream::Stderr, bytes.len());
                }
                stderr_bytes += bytes.len();
            }
            Ok(PipelineEvent::Wrote { .. }) => {}
            Ok(PipelineEvent::Ended { status, .. }) => exit = ShellExit::Ended(status),
            Err(error) => exit = ShellExit::Failed(ProcessFailure::of(&error)),
        }
    }
    (exit, stderr_bytes)
}

/// Why a capture stopped reading what its shell printed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReadEnd {
    Complete,
    TimedOut,
    TooLarge,
    StdoutClosed,
    Interrupted,
}

impl ReadEnd {
    const fn label(self) -> &'static str {
        match self {
            Self::Complete => "complete",
            Self::TimedOut => "timed_out",
            Self::TooLarge => "too_large",
            Self::StdoutClosed => "stdout_closed_before_end_marker",
            Self::Interrupted => "interrupted",
        }
    }

    const fn outcome(self) -> Result<(), CaptureFailure> {
        match self {
            Self::Complete => Ok(()),
            Self::TimedOut => Err(CaptureFailure::TimedOut),
            Self::TooLarge => Err(CaptureFailure::TooLarge),
            Self::StdoutClosed | Self::Interrupted => Err(CaptureFailure::Incomplete),
        }
    }
}

/// Why a host could not run a capture's shell to its end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessFailure {
    NotFound,
    TimedOut,
    Stopped,
    SpawnFailed,
}

impl ProcessFailure {
    const fn of(error: &ProcessError) -> Self {
        match error {
            ProcessError::NotFound(_) => Self::NotFound,
            ProcessError::Timeout(_) => Self::TimedOut,
            ProcessError::Cancelled => Self::Stopped,
            ProcessError::SpawnFailed(_) => Self::SpawnFailed,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::TimedOut => "timed_out",
            Self::Stopped => "stopped",
            Self::SpawnFailed => "spawn_failed",
        }
    }
}

/// How a capture's shell ended, as far as its host reported it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellExit {
    Ended(ExitStatus),
    Failed(ProcessFailure),
    Unreported,
}

/// The lines one capture traces: how far it got and how long each step took,
/// in counts and times only, because what a shell prints holds secrets.
struct CaptureTrace<'a> {
    tracer: &'a Tracer,
    started: Duration,
}

impl<'a> CaptureTrace<'a> {
    fn begin(tracer: &'a Tracer, shell: SnapshotShell) -> Self {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "shell snapshot capture started shell={}",
            shell.label()
        );
        Self {
            tracer,
            started: tracer.clock().elapsed(),
        }
    }

    fn elapsed_ms(&self) -> u128 {
        self.tracer.clock().elapsed().saturating_sub(self.started).as_millis()
    }

    fn spawned(&self) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture spawned elapsed_ms={}",
            self.elapsed_ms()
        );
    }

    fn spawn_failed(&self, error: &ProcessError) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture spawn failed err={} elapsed_ms={}",
            ProcessFailure::of(error).label(),
            self.elapsed_ms()
        );
    }

    fn first_output(&self, stream: PipelineStream, bytes: usize) {
        let stream = match stream {
            PipelineStream::Stdout => "stdout",
            PipelineStream::Stderr => "stderr",
        };
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture first {stream} bytes={bytes} elapsed_ms={}",
            self.elapsed_ms()
        );
    }

    fn read_ended(&self, end: ReadEnd, payload_bytes: usize, stderr_bytes: usize) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture read ended reason={} payload_bytes={payload_bytes} stderr_bytes={stderr_bytes} elapsed_ms={}",
            end.label(),
            self.elapsed_ms()
        );
    }

    fn settled(&self, stderr_bytes: usize) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture settled stderr_bytes={stderr_bytes} elapsed_ms={}",
            self.elapsed_ms()
        );
    }

    fn stopping(&self) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture stopping process group elapsed_ms={}",
            self.elapsed_ms()
        );
    }

    fn exited(&self, exit: ShellExit) {
        let elapsed_ms = self.elapsed_ms();
        match exit {
            ShellExit::Ended(ExitStatus::Code(code)) => trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "shell snapshot capture shell exited code={code} elapsed_ms={elapsed_ms}"
            ),
            ShellExit::Ended(ExitStatus::Signal(signal)) => trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "shell snapshot capture shell signaled signal={signal} elapsed_ms={elapsed_ms}"
            ),
            ShellExit::Failed(failure) => trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "shell snapshot capture shell ended err={} elapsed_ms={elapsed_ms}",
                failure.label()
            ),
            ShellExit::Unreported => trace_log!(
                self.tracer,
                TRACE_SCOPE,
                "shell snapshot capture shell ended without a status elapsed_ms={elapsed_ms}"
            ),
        }
    }

    fn overran(&self) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture finished past its deadline elapsed_ms={}",
            self.elapsed_ms()
        );
    }

    fn parsed(&self, state: &CapturedShellState) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture payload parsed env_entries={} names={} replay_bytes={}",
            state.environment().len(),
            state.names().len(),
            state.replay().len()
        );
    }

    fn rejected(&self, error: DecodeError) {
        trace_log!(
            self.tracer,
            TRACE_SCOPE,
            "shell snapshot capture payload rejected err={}",
            error.label()
        );
    }
}

impl StartupCapture for ShellCapture {
    fn capture(&self, request: &CaptureRequest<'_>) -> Result<CapturedShellState, CaptureFailure> {
        futures_executor::block_on(self.read(request))
    }
}

fn end_marker(nonce: &SnapshotNonce) -> Vec<u8> {
    let mut marker = Vec::with_capacity(64);
    marker.push(0);
    marker.extend_from_slice(b"TROGONAISNAP:");
    marker.extend_from_slice(nonce.as_hex().as_bytes());
    marker.extend_from_slice(b":END");
    marker.push(0);
    marker
}

/// Makes `owner` the one every command in this process shares.
///
/// Only a composition root that runs commands on this machine with the
/// person's own shell calls this. One that runs them anywhere else, or embeds
/// The runtime in something that is not a person's terminal, leaves it alone, and every
/// command reads its startup files itself, as before. A second call changes
/// nothing.
pub fn install(owner: ShellSnapshots) {
    let _ = INSTALLED.set(owner);
}

/// The owner this process shares, when it has one.
#[must_use]
pub fn installed() -> Option<&'static ShellSnapshots> {
    INSTALLED.get()
}

/// The binding a command approved now carries, when `owner` captures the
/// startup files it is going to run.
#[must_use]
pub fn startup_approval(owner: Option<&ShellSnapshots>) -> StartupApproval {
    owner.map_or(StartupApproval::Unbound, |owner| {
        owner.check_startup_files();
        StartupApproval::Epoch(owner.approval_epoch())
    })
}

#[cfg(test)]
mod tests;
