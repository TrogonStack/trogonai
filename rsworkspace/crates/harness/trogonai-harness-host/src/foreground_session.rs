//! Being the supervisor a captured command runs under.
//!
//! Everything that copy needs from the machine is here, because none of it can
//! be reached without `unsafe`: taking over a session, catching the signal that
//! asks it to stop, adopting the orphans below it, and ending the way its
//! target ended. The watching itself is not here. It is a loop over a process
//! table and a clock, and it lives with the rest of the command machinery.
//!
//! The handshake is two bytes and it is not decoration. The parent cannot write
//! the script until the session exists, because a script written first would be
//! read by whichever process holds the pipe when the write lands; and the
//! supervisor cannot read more than the one release byte, because everything
//! after it belongs to the target, which inherits the same standard input.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;

use std::time::Duration;

use crate::process::{Command, ExitStatus, PipelineEvents, ProcessError};
use crate::process_lineage::ProcessId;

/// The byte a supervisor writes to its standard error once its session exists.
///
/// A control character rather than a word, because the parent is reading the
/// same pipe the target's complaints will come out of a moment later, and
/// anything printable would also be something a command could print.
pub const READY_BYTE: u8 = 0x1e;

/// The byte a parent writes to release a supervisor that has announced itself.
pub const RELEASE_BYTE: u8 = 0x06;

/// Why the machine would not do what a supervisor asked.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SupervisorError {
    /// This host has no sessions, or no way to start a process inside one.
    #[error("this host cannot run a command in a session of its own")]
    Unsupported,
    /// The host could have, and did not.
    #[error("the supervisor could not be set up: {0}")]
    Refused(String),
    /// The parent's go-ahead never came, or was not the byte agreed on.
    #[error("the supervisor was never released")]
    NotReleased,
}

/// Whether this process has been asked to stop.
///
/// The flag is the same here, and it is handed out rather than reached for, so a loop can be
/// tested against a request that never arrives, one that arrives at the start, and one that
/// arrives halfway.
#[derive(Debug, Clone, Default)]
pub struct TerminationWatch {
    flag: Arc<AtomicBool>,
}

impl TerminationWatch {
    /// A watch nobody has raised.
    #[must_use]
    pub fn quiet() -> Self {
        Self::default()
    }

    /// A watch reading the flag `flag`, which the host raises.
    #[must_use]
    pub const fn over(flag: Arc<AtomicBool>) -> Self {
        Self { flag }
    }

    /// A watch already raised, which a loop reads as "stop now".
    #[must_use]
    pub fn raised() -> Self {
        let watch = Self::default();
        watch.raise();
        watch
    }

    /// Raises it, the way the signal handler does.
    pub fn raise(&self) {
        self.flag.store(true, Ordering::SeqCst);
    }

    /// Whether this process has been asked to stop.
    #[must_use]
    pub fn requested(&self) -> bool {
        self.flag.load(Ordering::SeqCst)
    }
}

/// Whether the target starts running or starts stopped.
///
/// macOS needs the target held still until its process group has been read,
/// because a command that exits before the first reading leaves nothing to
/// follow and its children look like they were never started by anybody.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetStart {
    /// Running from the moment it exists.
    #[default]
    Running,
    /// Stopped, until somebody continues it.
    Suspended,
}

/// How a supervisor should end, once its target has.
///
/// Here the decision and the ending are apart, so the deciding is a value a test can read and
/// the process only ends in the one place a process may end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SupervisorExit {
    /// Exit with this code, which is the target's own.
    Code(u8),
    /// End by taking the same signal the target took, so whoever started the runtime
    /// sees the ending the command actually had rather than a number standing
    /// in for it.
    ///
    /// The number is the platform's, which is the only thing that can be
    /// raised, and it is the number [`ExitStatus::Signal`] carries.
    Reraise(i32),
}

impl SupervisorExit {
    /// What ending `status` means for the supervisor watching it.
    #[must_use]
    pub fn of(status: Option<ExitStatus>) -> Self {
        match status {
            Some(ExitStatus::Code(code)) => Self::Code(code.rem_euclid(256) as u8),
            Some(ExitStatus::Signal(signal)) => Self::Reraise(signal),
            None => Self::Code(127),
        }
    }

    /// The code this ending becomes when the signal cannot be re-raised.
    #[must_use]
    pub const fn code(self) -> u8 {
        match self {
            Self::Code(code) => code,
            Self::Reraise(signal) => 128u8.wrapping_add(signal as u8),
        }
    }
}

/// The target a supervisor is watching.
///
/// Here it is a handle, because a supervisor asks it only four things and every one of them is
/// something a host does rather than something a struct holds.
#[async_trait]
pub trait SupervisedTarget: Send {
    /// The number the machine knows the target by, when it has one.
    fn pid(&self) -> Option<ProcessId>;

    /// How the target ended, or [`None`] while it is still running.
    ///
    /// Asked in a loop and must not block: the supervisor has descendants to
    /// re-read and a termination request to notice between two askings.
    async fn ended(&mut self) -> Option<ExitStatus>;

    /// Stops the target outright.
    async fn kill(&mut self);

    /// Waits for the target to end, and reaps it.
    async fn reap(&mut self) -> Option<ExitStatus>;
}

/// What a foreground-session supervisor needs from the machine it runs on.
///
/// One trait rather than seven, because nothing implements a part of this: a
/// host either can put a process in a session of its own and hand it the
/// terminal, or it cannot, and then none of these mean anything.
#[async_trait]
pub trait ForegroundSupervisor: Send + Sync {
    /// Puts this process in a session of its own.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] when this host has no sessions, or when it
    /// refused.
    fn detach(&self) -> Result<(), SupervisorError>;

    /// Asks to be told when this process is asked to stop.
    ///
    /// The whole group is asked together, so the supervisor is asked at the
    /// same moment its target is. It stays alive anyway, because the target is
    /// owed the grace period the request starts.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] when the host would not report it.
    fn watch_termination(&self) -> Result<TerminationWatch, SupervisorError>;

    /// Asks to inherit whatever the target orphans.
    ///
    /// A no-op where the machine has no such thing to offer, which is not a
    /// failure: it costs the supervisor a way of seeing descendants that
    /// re-parented, not the ability to supervise.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] when the host could have and refused.
    fn adopt_orphans(&self) -> Result<(), SupervisorError>;

    /// Tells the parent the session exists.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError`] when the byte could not be written.
    async fn announce_ready(&self) -> Result<(), SupervisorError>;

    /// Waits for the parent's go-ahead, and reads nothing past it.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError::NotReleased`] when the input ended first, or
    /// carried something other than the byte agreed on.
    async fn await_release(&self) -> Result<(), SupervisorError>;

    /// Tells the parent, in a line only the parent can recognise, that the
    /// target could not be started at all.
    ///
    /// Best effort and unreported: this is what runs when there is already
    /// nothing left to do but exit.
    async fn report_launch_failure(&self, marker: &str);

    /// Starts the target inside this session.
    ///
    /// The target inherits standard input, output, and error, because it is
    /// the process the person is talking to. What is left of standard input
    /// after [`Self::await_release`] is the script, and it is the target that
    /// reads it.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when the target could not be started.
    async fn start_target(
        &self,
        command: Command,
        start: TargetStart,
    ) -> Result<Box<dyn SupervisedTarget>, ProcessError>;

    /// Ends this process the way `exit` says, taking the target's signal for
    /// its own where it can.
    ///
    /// Returns only when the ending did not happen, which leaves the caller to
    /// exit on the code [`SupervisorExit::code`] gives.
    fn end(&self, exit: SupervisorExit);
}

/// How far a supervisor got before the caller gave up on it.
///
/// Which one it is decides what the caller ends: before the ready byte the supervisor is still
/// in the caller's own session and only it may be signalled, and after it the supervisor is a
/// session of its own and the whole of it goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SessionPhase {
    /// It has not said it is ready.
    #[default]
    BeforeReady,
    /// It has a session of its own.
    GroupReady,
}

impl SessionPhase {
    /// The phase as it is written in a trace line.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BeforeReady => "pre_ready",
            Self::GroupReady => "group_ready",
        }
    }
}

/// What waiting for a supervisor's ready byte turned up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadySignal {
    /// It said it is ready.
    Ready,
    /// It said something that is not the ready byte.
    Malformed,
    /// It ended without saying anything.
    Ended,
    /// It has not said anything yet, and the wait was only this long.
    Waiting,
}

/// A supervisor this process started and is waiting on.
///
/// The three reaches are these four methods, and nothing else in the run needs a pipe.
#[async_trait]
pub trait SupervisorHandle: Send {
    /// Waits up to `within` for the supervisor to say it is ready.
    ///
    /// Answers [`ReadySignal::Waiting`] rather than blocking for however long
    /// the whole setup is allowed, so the caller keeps deciding whether the run
    /// it belongs to is still wanted.
    async fn ready(&mut self, within: Duration) -> ReadySignal;

    /// Releases the supervisor and hands the target its script.
    ///
    /// The release byte and the script go through together because they are one
    /// write as far as the target is concerned: what is left on the pipe after
    /// the supervisor has taken its one byte is the script.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when the write failed. Whether the supervisor
    /// read the byte is not knowable from the failure.
    async fn release(&mut self, script: &[u8]) -> Result<(), ProcessError>;

    /// What the target writes, from here on.
    ///
    /// Answers `None` after the first call: the bytes go to one reader, and a
    /// second one would be reading the ones the first left.
    fn output(&mut self) -> Option<PipelineEvents>;

    /// Ends the supervisor, reaching as far as `phase` says it may.
    async fn end(&mut self, phase: SessionPhase);
}

/// Something that can start this runtime again as a supervisor.
#[async_trait]
pub trait ForegroundSessions: Send + Sync {
    /// Where this runtime is on disk.
    ///
    /// # Errors
    ///
    /// Returns [`SupervisorError::Unsupported`] when the host cannot say where
    /// it is running from, which is the one thing a second copy needs.
    fn executable(&self) -> Result<String, SupervisorError>;

    /// Starts `command` as a supervisor, with all three of its pipes held.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when it could not be started.
    async fn start(&self, command: Command) -> Result<Box<dyn SupervisorHandle>, ProcessError>;
}
