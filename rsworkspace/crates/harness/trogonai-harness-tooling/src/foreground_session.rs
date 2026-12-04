//! Watching a captured command, and everything it started, from inside its own
//! session.
//!
//! What the machine has to do for that copy is [`ForegroundSupervisor`], all of
//! it, because none of it can be reached without `unsafe`. What is here is the
//! deciding: when a termination request starts the grace period, when the grace
//! period runs out and the polite signal becomes the final one, how many quiet
//! scans mean a tree is actually empty, and what ending the supervisor should
//! pass on. That is the part worth a test and it is all reachable with a fixed
//! clock and a scripted process table.
//!
//! The parent's half of the handshake is here too: what a supervisor is
//! started as, how long its caller waits for the ready byte, and how far the
//! caller reaches when it gives up on one. The collecting of what the target
//! then writes is not, because that is the same collecting every other shell
//! run does.

use std::time::Duration;

use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{
    AgentIdentity, CancelToken, Clock, Command, Entropy, ExitStatus, ForegroundSupervisor, ProcessGroupState,
    ProcessId, ProcessLineage, ReadySignal, SessionId, SessionPhase, SessionState, Signal, SupervisedTarget,
    SupervisorError, SupervisorExit, SupervisorHandle, TargetStart, TerminationWatch, Timer, trace_log,
};
use trogonai_harness_permissions::command_effect::TargetOs;

use crate::direct_run::{RunControl, RunDeadline, TerminationCause, now_ms};
use crate::process_tree::{CompletionDelivery, ProcessTree};

mod constants;
use constants::{CLEANUP_WAIT, POLL_INTERVAL, QUIET_SCANS, TERMINATION_GRACE, TRACE_SCOPE};
pub use constants::{
    FAILURE_NONCE_BYTES, FOREGROUND_SESSION_TOKEN, LAUNCH_ERROR_NAME_BYTES, LAUNCH_FAILURE_EXIT_CODE,
    LAUNCH_FAILURE_PREFIX, READY_POLL, SETUP_TIMEOUT,
};

/// Whether `args` are a re-run of the runtime asking to be a supervisor.
///
/// Read before anything else the runtime does with its arguments, because a supervisor
/// does not have a command line in the sense the rest of the runtime means: it has a
/// token, a nonce, and the argv of somebody else's command.
#[must_use]
pub fn is_foreground_session_invocation(args: &[String]) -> bool {
    args.first().is_some_and(|first| first == FOREGROUND_SESSION_TOKEN)
}

/// Why a supervisor could not be run at all.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BootstrapError {
    /// The arguments were not a supervisor invocation, or carried no target.
    #[error("this is not a foreground session invocation")]
    NotAnInvocation,
    /// The machine would not set the supervisor up.
    #[error(transparent)]
    Host(#[from] SupervisorError),
    /// The process table could not be read, so nothing could be followed.
    #[error("the processes this command started could not be followed")]
    Unfollowable,
}

/// Why the target could not be started, as the supervisor reported it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ForegroundLaunchError {
    /// The supervisor named the reason, in the machine's own words.
    #[error("the command could not be started: {0}")]
    Named(String),
    /// It failed and the reason did not survive the trip back.
    #[error("the command could not be started")]
    Unexplained,
}

impl ForegroundLaunchError {
    /// The failure `name` stands for, or [`Self::Unexplained`] when `name` is
    /// empty or longer than a name may be.
    #[must_use]
    pub fn named(name: &str) -> Self {
        if name.is_empty() || name.len() > LAUNCH_ERROR_NAME_BYTES {
            Self::Unexplained
        } else {
            Self::Named(name.to_owned())
        }
    }
}

/// The machine and the clock a supervisor runs against.
pub struct SupervisorSeams<'run> {
    /// Everything the supervisor needs the machine to do for it.
    pub host: &'run dyn ForegroundSupervisor,
    /// Reads and signals the processes the target started.
    pub lineage: &'run dyn ProcessLineage,
    /// Reads the wall clock the grace period is measured against.
    pub clock: &'run dyn Clock,
    /// Waits between two readings of the process table.
    pub timer: &'run dyn Timer,
    /// Where the supervisor says what it signalled.
    pub tracer: &'run Tracer,
    /// The machine, which decides three things about how a target is watched.
    pub target_os: TargetOs,
}

impl std::fmt::Debug for SupervisorSeams<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SupervisorSeams")
            .field("target_os", &self.target_os)
            .finish_non_exhaustive()
    }
}

/// Runs the supervisor half of a captured command and reports how to end.
///
/// `args` are the supervisor's own arguments: the token, the nonce that tags a
/// launch-failure line, and then the target's argv. `cwd` is where the target
/// runs, which the parent already resolved.
///
/// # Errors
///
/// Returns [`BootstrapError`] when the arguments are not a supervisor
/// invocation, or when the machine would not put this process in a session of
/// its own. A target that could not be started is not an error here: it is
/// reported to the parent through the tagged line and becomes
/// [`LAUNCH_FAILURE_EXIT_CODE`], because that is the only channel a supervisor
/// that has already given its terminal away still has.
pub async fn run_foreground_session_bootstrap(
    args: &[String],
    cwd: Option<&str>,
    seams: SupervisorSeams<'_>,
) -> Result<SupervisorExit, BootstrapError> {
    if !is_foreground_session_invocation(args) || args.len() < 3 {
        return Err(BootstrapError::NotAnInvocation);
    }
    seams.host.detach()?;
    seams.host.announce_ready().await?;
    seams.host.await_release().await?;

    let termination = seams.host.watch_termination()?;
    if seams.target_os == TargetOs::Linux {
        seams.host.adopt_orphans()?;
    }

    let mut command = Command::new(args[2].clone());
    for argument in &args[3..] {
        command = command.arg(argument.clone());
    }
    if let Some(directory) = cwd {
        command = command.current_dir(directory);
    }
    AgentIdentity::TROGONAI.announce_to(&mut command);
    let start = if seams.target_os == TargetOs::MacOs {
        TargetStart::Suspended
    } else {
        TargetStart::Running
    };

    let mut target = match seams.host.start_target(command, start).await {
        Ok(target) => target,
        Err(error) => {
            report_launch_failure(seams.host, &args[1], &error.to_string()).await;
            return Ok(SupervisorExit::Code(LAUNCH_FAILURE_EXIT_CODE));
        }
    };

    match supervise(target.as_mut(), &termination, &seams).await {
        Ok(status) => Ok(SupervisorExit::of(status)),
        Err(error) => {
            target.kill().await;
            let _ = target.reap().await;
            report_launch_failure(seams.host, &args[1], &error.to_string()).await;
            Ok(SupervisorExit::Code(LAUNCH_FAILURE_EXIT_CODE))
        }
    }
}

/// Writes the nonce-tagged line the parent recognises as a launch failure.
async fn report_launch_failure(host: &dyn ForegroundSupervisor, nonce: &str, reason: &str) {
    let name: String = reason.chars().take(LAUNCH_ERROR_NAME_BYTES).collect();
    host.report_launch_failure(&format!("{LAUNCH_FAILURE_PREFIX}{nonce}:{name}\n"))
        .await;
}

/// Watches `target` and everything it starts until nothing is left running.
///
/// Returns how the target itself ended; the descendants have no ending worth reporting, only a
/// state worth reaching.
///
/// # Errors
///
/// Returns [`BootstrapError::Unfollowable`] when the process table cannot be
/// read at all, which is the one failure that makes the whole watch pointless.
pub async fn supervise(
    target: &mut dyn SupervisedTarget,
    termination: &TerminationWatch,
    seams: &SupervisorSeams<'_>,
) -> Result<Option<ExitStatus>, BootstrapError> {
    let target_pid = target.pid().ok_or(BootstrapError::Unfollowable)?;
    let mut descendants = ProcessTree::new();

    if seams.target_os == TargetOs::MacOs {
        follow(&mut descendants, seams, target_pid, termination).await?;
        let _ = seams.lineage.signal(target_pid, Signal::Continue).await;
    }

    let mut watch = TerminationSchedule::default();

    loop {
        follow(&mut descendants, seams, target_pid, termination).await?;
        let now = now_ms(seams.clock);
        if termination.requested() {
            watch.advance(&descendants, seams, now).await;
        }

        if let Some(status) = target.ended().await {
            follow(&mut descendants, seams, target_pid, termination).await?;
            if watch.started_ms.is_none() && termination.requested() {
                watch.begin(&descendants, seams, now_ms(seams.clock)).await;
            }
            if watch.started_ms.is_some() {
                drain_after_termination(&mut descendants, seams, target_pid, termination, &mut watch).await?;
                return Ok(Some(status));
            }
            let cleanup = chase_completed_target(&mut descendants, seams, target_pid, termination).await?;
            if cleanup.terminated > 0 || cleanup.kept_detached > 0 || cleanup.incomplete {
                trace_log!(
                    seams.tracer,
                    TRACE_SCOPE,
                    "captured command target completed; tracked descendants terminated count={} detached daemons kept count={} incomplete={}",
                    cleanup.terminated,
                    cleanup.kept_detached,
                    cleanup.incomplete
                );
            }
            return Ok(Some(status));
        }
        seams.timer.sleep(POLL_INTERVAL).await;
    }
}

/// How far a termination request has got.
///
/// They are one thing: a request that has not started, one inside its grace period, and one
/// past it.
#[derive(Debug, Clone, Copy, Default)]
struct TerminationSchedule {
    started_ms: Option<i64>,
    forced: bool,
}

impl TerminationSchedule {
    /// Starts the grace period and asks everything outside the runtime's own group to
    /// stop.
    ///
    /// The runtime's own group is spared because the supervisor is in it: a walk that
    /// signalled the group would kill the process doing the walking, and the
    /// target is already being asked to stop by whoever asked the group.
    async fn begin(&mut self, descendants: &ProcessTree, seams: &SupervisorSeams<'_>, now_ms: i64) {
        self.started_ms = Some(now_ms);
        let group = spared_group(seams).await;
        let summary = descendants.signal(seams.lineage, Signal::Terminate, group).await;
        trace_log!(
            seams.tracer,
            TRACE_SCOPE,
            "captured command termination reached tracked descendants count={}",
            summary.delivered
        );
    }

    /// Starts the grace period, or ends it once it has run out.
    async fn advance(&mut self, descendants: &ProcessTree, seams: &SupervisorSeams<'_>, now_ms: i64) {
        match self.started_ms {
            None => self.begin(descendants, seams, now_ms).await,
            Some(started_ms) if !self.forced && grace_elapsed(started_ms, now_ms) => {
                self.forced = true;
                force_kill(descendants, seams).await;
            }
            Some(_) => {}
        }
    }
}

/// The process group a termination walk leaves alone.
///
/// The runtime's own, because the supervisor is in it. A walk that signalled the group
/// would kill the process doing the walking, and everything in that group has
/// already been asked to stop by whoever asked the group. A machine that will
/// not say which group this is spares nothing, which is the safe way round:
/// [`ProcessTree::signal`] skips a process whose group it cannot read.
async fn spared_group(seams: &SupervisorSeams<'_>) -> Option<trogonai_harness_host::ProcessGroupId> {
    let own = seams.lineage.own_pid()?;
    match seams.lineage.process_group(own).await {
        ProcessGroupState::Found(group) => Some(group),
        ProcessGroupState::Vanished | ProcessGroupState::Unavailable => None,
    }
}

/// Whether the grace period that began at `started_ms` is over at `now_ms`.
const fn grace_elapsed(started_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(started_ms) >= TERMINATION_GRACE.as_millis() as i64
}

/// Whether the cleanup window that began at `started_ms` is over at `now_ms`.
const fn cleanup_elapsed(started_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(started_ms) >= (TERMINATION_GRACE.as_millis() + CLEANUP_WAIT.as_millis()) as i64
}

/// Kills everything still being followed, and says how much that reached.
async fn force_kill(descendants: &ProcessTree, seams: &SupervisorSeams<'_>) {
    let summary = descendants.signal(seams.lineage, Signal::Kill, None).await;
    trace_log!(
        seams.tracer,
        TRACE_SCOPE,
        "captured command force-killed tracked descendants count={}",
        summary.delivered
    );
}

/// Re-reads the tree under `target_pid`, widening the walk where the machine
/// needs it widened.
///
/// On Linux the supervisor has adopted the orphans, so its own children are part of the tree.
/// On macOS nothing re-parents to it, and a termination request is the moment worth paying for
/// the wider walk: a descendant that escaped by re-parenting to init is exactly what would
/// otherwise outlive the run.
async fn follow(
    descendants: &mut ProcessTree,
    seams: &SupervisorSeams<'_>,
    target_pid: ProcessId,
    termination: &TerminationWatch,
) -> Result<(), BootstrapError> {
    descendants
        .follow(seams.lineage, target_pid)
        .await
        .map_err(|_| BootstrapError::Unfollowable)?;
    match seams.target_os {
        TargetOs::Linux => {
            if let Some(own) = seams.lineage.own_pid() {
                descendants
                    .follow_also(seams.lineage, own)
                    .await
                    .map_err(|_| BootstrapError::Unfollowable)?;
            }
        }
        TargetOs::MacOs if termination.requested() => {
            descendants
                .follow_orphaned(seams.lineage)
                .await
                .map_err(|_| BootstrapError::Unfollowable)?;
        }
        _ => {}
    }
    Ok(())
}

/// Waits out a termination request the target has already answered.
///
/// Two endings: the tree goes quiet, or the cleanup window past the grace period runs out and
/// whatever is left is left. Nothing here waits forever, because the person asked for this run
/// to stop and a supervisor that would not stop is the thing they asked about.
async fn drain_after_termination(
    descendants: &mut ProcessTree,
    seams: &SupervisorSeams<'_>,
    target_pid: ProcessId,
    termination: &TerminationWatch,
    watch: &mut TerminationSchedule,
) -> Result<(), BootstrapError> {
    let Some(started_ms) = watch.started_ms else {
        return Ok(());
    };
    let mut quiet = 0u8;
    loop {
        follow(descendants, seams, target_pid, termination).await?;
        let now = now_ms(seams.clock);
        if !watch.forced && grace_elapsed(started_ms, now) {
            watch.forced = true;
            force_kill(descendants, seams).await;
        }
        if watch.forced {
            let _ = descendants.signal(seams.lineage, Signal::Kill, None).await;
        }
        if descendants.any_alive(seams.lineage).await {
            quiet = 0;
        } else {
            quiet += 1;
            if quiet >= QUIET_SCANS {
                return Ok(());
            }
        }
        if watch.forced && cleanup_elapsed(started_ms, now) {
            return Ok(());
        }
        seams.timer.sleep(POLL_INTERVAL).await;
    }
}

/// What chasing a finished target's descendants did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct CompletedTargetCleanup {
    terminated: usize,
    kept_detached: usize,
    /// The latest pass could not inspect or signal every tracked process.
    incomplete: bool,
}

impl CompletedTargetCleanup {
    fn record(&mut self, delivery: CompletionDelivery) {
        self.terminated += delivery.delivery.delivered;
        self.kept_detached = delivery.kept_detached;
        self.incomplete = delivery.delivery.incomplete;
    }
}

/// Chases what a target that finished on its own left in its session.
///
/// Nobody asked for this run to stop, so nothing is owed a grace period: a process still
/// holding a port after the command that started it has already reported success is not
/// shutting down, it is left over. A daemon that moved to a session of its own is the
/// exception, so a background server a tool starts survives between calls. Cancellation,
/// timeout and owner loss still stop it.
async fn chase_completed_target(
    descendants: &mut ProcessTree,
    seams: &SupervisorSeams<'_>,
    target_pid: ProcessId,
    termination: &TerminationWatch,
) -> Result<CompletedTargetCleanup, BootstrapError> {
    let command_session = command_session(seams).await;
    let started_ms = now_ms(seams.clock);
    let mut cleanup = CompletedTargetCleanup::default();
    let mut quiet = 0u8;
    while now_ms(seams.clock).saturating_sub(started_ms) < CLEANUP_WAIT.as_millis() as i64 {
        follow(descendants, seams, target_pid, termination).await?;
        cleanup.record(stop_attached(descendants, seams, command_session).await);
        if any_attached_alive(descendants, seams, command_session).await {
            quiet = 0;
        } else {
            quiet += 1;
            if quiet >= QUIET_SCANS {
                return Ok(cleanup);
            }
        }
        seams.timer.sleep(POLL_INTERVAL).await;
    }
    follow(descendants, seams, target_pid, termination).await?;
    cleanup.record(stop_attached(descendants, seams, command_session).await);
    Ok(cleanup)
}

/// The session the supervisor made for itself, which its target started in.
///
/// [`None`] when the machine cannot say, and then nothing is told apart as a
/// daemon: every descendant is chased the way it was before sessions were
/// read.
async fn command_session(seams: &SupervisorSeams<'_>) -> Option<SessionId> {
    let own = seams.lineage.own_pid()?;
    match seams.lineage.session(own).await {
        SessionState::Found(session) => Some(session),
        SessionState::Vanished | SessionState::Unavailable => None,
    }
}

async fn stop_attached(
    descendants: &ProcessTree,
    seams: &SupervisorSeams<'_>,
    command_session: Option<SessionId>,
) -> CompletionDelivery {
    match command_session {
        Some(session) => descendants.signal_attached(seams.lineage, Signal::Kill, session).await,
        None => CompletionDelivery {
            delivery: descendants.signal(seams.lineage, Signal::Kill, None).await,
            kept_detached: 0,
        },
    }
}

async fn any_attached_alive(
    descendants: &ProcessTree,
    seams: &SupervisorSeams<'_>,
    command_session: Option<SessionId>,
) -> bool {
    match command_session {
        Some(session) => descendants.any_attached_alive(seams.lineage, session).await,
        None => descendants.any_alive(seams.lineage).await,
    }
}

/// What the probe has decided about the bytes it has been handed so far.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProbeStatus {
    /// Everything so far is the start of the marker, and might be all of it.
    Matching,
    /// It is not the marker, so everything is the target's own complaint.
    Passthrough,
    /// It was the marker, so everything after it is the reason.
    Failed,
}

/// Reads a supervisor's standard error for the one line only a supervisor
/// writes.
///
/// A supervisor that could not start its target has already given the terminal away, so the
/// only way it can say why is to write it where the target's own complaints would have gone.
/// The marker is a NUL, a fixed prefix, and a nonce this run made up, and the nonce is the part
/// that matters: a command that prints the prefix on purpose cannot print a number it was never
/// told.
///
/// That is kept, because it is what makes the probe cost nothing for the overwhelming majority
/// of runs, in which the very first byte the target writes is not a NUL.
#[derive(Debug, Clone)]
pub struct LaunchFailureProbe {
    expected: Vec<u8>,
    status: ProbeStatus,
    pending: Vec<u8>,
    error_name: Vec<u8>,
    error_name_done: bool,
    error_name_invalid: bool,
}

impl LaunchFailureProbe {
    /// A probe looking for the marker `nonce` tags.
    #[must_use]
    pub fn watching_for(nonce: &str) -> Self {
        Self {
            expected: format!("{LAUNCH_FAILURE_PREFIX}{nonce}:").into_bytes(),
            status: ProbeStatus::Matching,
            pending: Vec::new(),
            error_name: Vec::new(),
            error_name_done: false,
            error_name_invalid: false,
        }
    }

    /// Takes `bytes` from the supervisor's standard error, and puts whatever
    /// belongs to the target into `passthrough`.
    pub fn append(&mut self, bytes: &[u8], passthrough: &mut Vec<u8>) {
        match self.status {
            ProbeStatus::Passthrough => {
                passthrough.extend_from_slice(bytes);
                return;
            }
            ProbeStatus::Failed => {
                self.append_error_name(bytes);
                return;
            }
            ProbeStatus::Matching => {}
        }

        for (index, byte) in bytes.iter().enumerate() {
            self.pending.push(*byte);
            if !self.expected.starts_with(&self.pending) {
                self.status = ProbeStatus::Passthrough;
                passthrough.append(&mut self.pending);
                passthrough.extend_from_slice(&bytes[index + 1..]);
                return;
            }
            if self.pending.len() == self.expected.len() {
                self.status = ProbeStatus::Failed;
                self.append_error_name(&bytes[index + 1..]);
                return;
            }
        }
    }

    /// Collects the reason, which runs to the end of the line and no further.
    fn append_error_name(&mut self, bytes: &[u8]) {
        if self.error_name_done {
            return;
        }
        for byte in bytes {
            if *byte == b'\n' {
                self.error_name_done = true;
                return;
            }
            if self.error_name.len() == LAUNCH_ERROR_NAME_BYTES {
                self.error_name_invalid = true;
                continue;
            }
            self.error_name.push(*byte);
        }
    }

    /// Lets go of a partial match that turned out to be the end of the output.
    ///
    /// A target that wrote the first three bytes of the marker and then exited
    /// wrote three bytes, and they are the target's. Without this they would be
    /// held back forever waiting for a fourth that is not coming.
    pub fn flush(&mut self, passthrough: &mut Vec<u8>) {
        if self.status != ProbeStatus::Matching || self.pending.is_empty() {
            return;
        }
        self.status = ProbeStatus::Passthrough;
        passthrough.append(&mut self.pending);
    }

    /// Why the target could not be started, given how the supervisor ended.
    ///
    /// Both halves have to agree: the exit code alone could be a command that chose to exit
    /// 125, and the marker alone could be a supervisor that wrote it and then had its target
    /// start after all.
    #[must_use]
    pub fn launch_error(&self, status: Option<ExitStatus>) -> Option<ForegroundLaunchError> {
        if status != Some(ExitStatus::Code(i32::from(LAUNCH_FAILURE_EXIT_CODE))) {
            return None;
        }
        if self.status != ProbeStatus::Failed {
            return None;
        }
        if self.error_name_invalid || !self.error_name_done {
            return Some(ForegroundLaunchError::Unexplained);
        }
        Some(ForegroundLaunchError::named(&String::from_utf8_lossy(&self.error_name)))
    }
}

#[cfg(test)]
mod tests;

/// A nonce naming this one supervisor, as hex.
///
/// It is what tells the supervisor's own complaint apart from a complaint the command wrote
/// that happens to look like one: the command cannot know a number it was never told.
#[must_use]
pub fn launch_nonce(entropy: &dyn Entropy) -> String {
    let mut bytes = [0u8; FAILURE_NONCE_BYTES];
    entropy.fill(&mut bytes);
    trogonai_harness_types::hex::encode(&bytes)
}

/// What a supervisor is started as, to run `argv`.
#[must_use]
pub fn supervisor_argv(executable: &str, nonce: &str, argv: &[String]) -> Vec<String> {
    let mut whole = Vec::with_capacity(argv.len() + 3);
    whole.push(executable.to_owned());
    whole.push(FOREGROUND_SESSION_TOKEN.to_owned());
    whole.push(nonce.to_owned());
    whole.extend_from_slice(argv);
    whole
}

/// Why a supervisor's session never came up.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SetupError {
    /// The run it belongs to was called off while the session was coming up.
    #[error("the run was called off before the session came up")]
    Stopped(TerminationCause),
    /// The supervisor never said it was ready.
    #[error("the session did not come up in the time it was given")]
    TimedOut,
    /// The supervisor ended before saying anything.
    #[error("the session ended before it came up")]
    Failed,
    /// The supervisor said something that is not the ready byte.
    #[error("the session said something that is not a ready signal")]
    Malformed,
}

/// What a parent watching a session come up is holding it to.
pub struct SetupWatch<'run> {
    /// The deadline of the run the session belongs to.
    pub deadline: RunDeadline,
    /// What the person cancels the run with.
    pub cancel: &'run CancelToken,
    /// What the setup allowance is measured against.
    pub clock: &'run dyn Clock,
}

impl std::fmt::Debug for SetupWatch<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupWatch")
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

impl SetupWatch<'_> {
    fn control(&self, now_ms: i64) -> RunControl {
        RunControl {
            cancelled: self.cancel.is_cancelled(),
            deadline_expired: self.deadline.expired_at(now_ms),
        }
    }
}

/// Waits for a supervisor to say it has a session of its own.
///
/// # Errors
///
/// Returns [`SetupError`] when the run was called off, when the allowance ran
/// out, or when the supervisor ended or said the wrong thing.
pub async fn await_ready(handle: &mut dyn SupervisorHandle, watch: &SetupWatch<'_>) -> Result<(), SetupError> {
    let started_ms = now_ms(watch.clock);
    loop {
        let now = now_ms(watch.clock);
        if let Some(cause) = watch.control(now).interruption() {
            return Err(SetupError::Stopped(cause));
        }
        let waited = Duration::from_millis(now.saturating_sub(started_ms).unsigned_abs());
        let Some(left) = SETUP_TIMEOUT.checked_sub(waited) else {
            return Err(SetupError::TimedOut);
        };
        if left.is_zero() {
            return Err(SetupError::TimedOut);
        }
        match handle.ready(READY_POLL.min(left)).await {
            ReadySignal::Ready => return Ok(()),
            ReadySignal::Malformed => return Err(SetupError::Malformed),
            ReadySignal::Ended => return Err(SetupError::Failed),
            ReadySignal::Waiting => {}
        }
    }
}

/// Ends a supervisor the caller has given up on.
///
/// Which phase it is in decides what may be reached: before the ready byte the supervisor is
/// still in this process's own session, and signalling the whole group there would take this
/// process with it.
pub async fn abandon(handle: &mut dyn SupervisorHandle, phase: SessionPhase, tracer: &Tracer) {
    trace_log!(
        tracer,
        TRACE_SCOPE,
        "foreground session cleanup phase={}",
        phase.as_str()
    );
    handle.end(phase).await;
}
