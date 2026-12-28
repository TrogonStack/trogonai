//! Subprocess execution.
//!
//! Absent on hosts that cannot spawn, which is why [`crate::Host::process`]
//! returns an `Option`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use futures_core::Stream;

use crate::cancel::CancelToken;

mod constants;
pub use constants::{TERMINATION_GRACE, TERMINATION_SETTLE_TIMEOUT};

/// Whether a forced kill long enough ago should stop waiting for output.
///
/// `None` means no forced kill has happened yet; `Some(instant)` is when it did.
#[must_use]
pub const fn termination_settle_expired(force_kill_at_ms: Option<i64>, now_ms: i64) -> bool {
    let Some(started_ms) = force_kill_at_ms else {
        return false;
    };
    now_ms >= started_ms && now_ms - started_ms >= TERMINATION_SETTLE_TIMEOUT.as_millis() as i64
}

/// Why a command run ended before its process reported a status on its own.
///
/// A run that finished cleanly is [`Self::Natural`]; one stopped because somebody asked or
/// because its deadline passed carries that reason through the rest of the pipeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TerminationSource {
    /// The process ended without an external stop.
    #[default]
    Natural,
    /// Somebody asked for the run to stop.
    Cancelled,
    /// The run outlasted the time it was given.
    TimedOut,
}

/// Whether a foreground run's termination reason should read as timed out.
///
/// A supervisor run may still be winding down after its target has ended; if the overall
/// deadline has passed while the source is still [`TerminationSource::Natural`], the result is
/// reported as timed out instead.
#[must_use]
pub const fn reconcile_foreground_termination_source(
    source: TerminationSource,
    deadline_ms: Option<i64>,
    now_ms: i64,
) -> TerminationSource {
    match source {
        TerminationSource::Cancelled | TerminationSource::TimedOut => source,
        TerminationSource::Natural => match deadline_ms {
            Some(deadline_ms) if now_ms >= deadline_ms => TerminationSource::TimedOut,
            Some(_) | None => TerminationSource::Natural,
        },
    }
}

/// A failed spawn or wait.
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    /// The executable was not found.
    #[error("command not found: {0}")]
    NotFound(String),
    /// The command exceeded its deadline and was killed.
    #[error("command timed out after {0:?}")]
    Timeout(Duration),
    /// The caller cancelled the command.
    #[error("command cancelled")]
    Cancelled,
    /// The host refused to spawn.
    #[error("spawn failed: {0}")]
    SpawnFailed(String),
}

/// How a process ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    /// Exited normally with this code.
    Code(i32),
    /// Killed by this signal.
    Signal(i32),
}

impl ExitStatus {
    /// Whether the process reported success.
    #[must_use]
    pub fn is_success(self) -> bool {
        matches!(self, Self::Code(0))
    }
}

/// What becomes of this process's own environment in the child.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ParentEnvironment {
    /// Kept, with [`Command::env`] laid over it.
    #[default]
    Kept,
    /// Cleared, so the child sees [`Command::env`] and nothing else.
    ///
    /// What a command that must not read a machine's configuration needs: a
    /// variable nobody named is a variable the child does not have.
    Cleared,
}

/// What becomes of a process a command started that moved to a session of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DetachedProcesses {
    /// It is left running, because leaving the command's session is how a
    /// program says it means to outlive the command.
    #[default]
    Kept,
    /// It ends with the command, however the command ended.
    ///
    /// What a command nobody watches is run with: there is nobody to tell that
    /// something was left running. A host finds such a process by a variable it
    /// put in the command's environment and by who started it, so one that
    /// cleared its environment and lost its parent can still get away.
    Ended,
}

/// A command to run.
#[derive(Debug, Clone)]
pub struct Command {
    /// Executable name or path.
    pub program: String,
    /// Arguments, not shell-expanded.
    pub args: Vec<String>,
    /// Working directory.
    pub cwd: Option<PathBuf>,
    /// The variables the child is given.
    pub env: BTreeMap<String, String>,
    /// What becomes of this process's own environment in the child.
    pub parent_environment: ParentEnvironment,
    /// Deadline after which the process is killed.
    pub timeout: Option<Duration>,
    /// Bytes to write to the child's stdin.
    pub stdin: Option<Vec<u8>>,
    /// What becomes of what it started and let go of.
    pub detached: DetachedProcesses,
}

impl Command {
    /// A command with no arguments and host defaults.
    #[must_use]
    pub fn new(program: impl Into<String>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            parent_environment: ParentEnvironment::Kept,
            timeout: None,
            stdin: None,
            detached: DetachedProcesses::Kept,
        }
    }

    /// The same command, taking everything it started with it when it ends.
    #[must_use]
    pub const fn ending_detached(mut self) -> Self {
        self.detached = DetachedProcesses::Ended;
        self
    }

    /// The same command, seeing only the variables it names.
    #[must_use]
    pub fn with_only(mut self, env: BTreeMap<String, String>) -> Self {
        self.env = env;
        self.parent_environment = ParentEnvironment::Cleared;
        self
    }

    /// Appends an argument.
    #[must_use]
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Sets the working directory.
    #[must_use]
    pub fn current_dir(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    /// Sets the deadline.
    #[must_use]
    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }
}

/// Whether the output a process left behind was read to its end.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum OutputCompleteness {
    /// Everything the command wrote was read.
    #[default]
    Complete,
    /// Collection stopped before the command's output was all read.
    Incomplete,
}

impl OutputCompleteness {
    /// Whether some of the output was never read.
    #[must_use]
    pub fn is_incomplete(self) -> bool {
        self == Self::Incomplete
    }
}

/// What a finished process produced.
#[derive(Debug, Clone)]
pub struct ProcessOutput {
    /// How it ended.
    pub status: ExitStatus,
    /// Captured stdout.
    pub stdout: Vec<u8>,
    /// Captured stderr.
    pub stderr: Vec<u8>,
    /// Whether stdout and stderr were read to their end.
    pub completeness: OutputCompleteness,
}

/// A captured run that either finished or hit its deadline.
///
/// Ordinary callers still see [`ProcessError::Timeout`] from
/// [`ProcessSpawn::run`] and [`ProcessSpawn::run_cancellable`]. A caller that
/// must keep bytes printed before the deadline uses
/// [`ProcessSpawn::run_cancellable_retaining`].
#[derive(Debug, Clone)]
pub enum RetainedProcess {
    /// The command ended on its own.
    Finished(ProcessOutput),
    /// The command exceeded its deadline. [`Self::TimedOut::output`] holds the
    /// bytes captured before the group was killed.
    TimedOut {
        /// The deadline that fired.
        timeout: Duration,
        /// Captured output, which may be empty on hosts that discard it.
        output: ProcessOutput,
    },
}

/// Something that can run commands.
#[async_trait]
pub trait ProcessSpawn: Send + Sync {
    /// Runs a command to completion, capturing its output.
    async fn run(&self, command: Command) -> Result<ProcessOutput, ProcessError>;

    /// Runs a command until it finishes or cancellation is requested.
    ///
    /// Hosts that spawn native children must override this to terminate and
    /// reap the child before returning a cancellation error.
    async fn run_cancellable(&self, command: Command, cancel: &CancelToken) -> Result<ProcessOutput, ProcessError> {
        if cancel.is_cancelled() {
            return Err(ProcessError::Cancelled);
        }
        match futures_util::future::select(Box::pin(self.run(command)), Box::pin(cancel.cancelled())).await {
            futures_util::future::Either::Left((output, _)) => output,
            futures_util::future::Either::Right(_) => Err(ProcessError::Cancelled),
        }
    }

    /// Runs a command and keeps bytes captured when its deadline fires.
    ///
    /// The default maps [`ProcessError::Timeout`] to an empty capture, so a
    /// host that has not kept the pipes still answers. Native hosts override
    /// this to return the bytes already read.
    async fn run_cancellable_retaining(
        &self,
        command: Command,
        cancel: &CancelToken,
    ) -> Result<RetainedProcess, ProcessError> {
        match self.run_cancellable(command, cancel).await {
            Ok(output) => Ok(RetainedProcess::Finished(output)),
            Err(ProcessError::Timeout(timeout)) => Ok(RetainedProcess::TimedOut {
                timeout,
                output: ProcessOutput {
                    status: ExitStatus::Signal(9),
                    stdout: Vec::new(),
                    stderr: Vec::new(),
                    completeness: OutputCompleteness::Incomplete,
                },
            }),
            Err(error) => Err(error),
        }
    }

    /// Runs a command holding this process's own terminal, capturing nothing.
    ///
    /// For the one kind of child whose whole point is that its output never
    /// arrives here: a platform credential prompt, which reads a secret from
    /// whoever is at the keyboard and stores it without the runtime ever holding it. A
    /// captured prompt is not a prompt, so [`Command::stdin`] is ignored and
    /// there is no output to return.
    ///
    /// Reports `None` when the host has no terminal to lend, which is every host
    /// that is not the machine the runtime is running on. A caller that gets `None` still
    /// has the ordinary path: ask for the secret itself and store it.
    async fn run_attached(&self, _command: Command) -> Option<Result<ExitStatus, ProcessError>> {
        None
    }
}

/// Which of a pipeline's streams a chunk came off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PipelineStream {
    /// What the last stage wrote for whoever ran the pipeline.
    Stdout,
    /// What any stage wrote about itself.
    Stderr,
}

/// Something a running pipeline did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PipelineEvent {
    /// A stage wrote these bytes to `stream`.
    Wrote {
        /// Which stage wrote them, counted from the front of the pipeline.
        ///
        /// A chunk carries where it came from because text is projected across
        /// chunk boundaries, and two stages writing at once are two boundaries.
        stage: usize,
        /// Which stream they came off.
        stream: PipelineStream,
        /// The bytes, exactly as they were read.
        bytes: Vec<u8>,
    },
    /// Every stage has ended, and this is how the last one ended.
    Ended {
        /// The last stage's status, which is the pipeline's.
        status: ExitStatus,
        /// Whether every stage's output was read to its end.
        completeness: OutputCompleteness,
    },
}

/// A running pipeline, read one event at a time.
///
/// Dropping it ends the run: every stage is signalled as a group and waited
/// for, so a caller that has seen enough stops the pipeline by no longer
/// holding it.
pub type PipelineEvents = Pin<Box<dyn Stream<Item = Result<PipelineEvent, ProcessError>> + Send>>;

/// A chain of commands, each stage's output feeding the next stage's input.
///
/// The first stage reads nothing and the last stage's output is the pipeline's.
/// What flows between stages is the operating system's business and is never
/// reported, because nobody downstream of the run ever sees it.
///
/// [`Command::timeout`] and [`Command::stdin`] are ignored on a stage: a
/// pipeline is given one deadline for the whole chain, and a stage's input is
/// the stage before it. [`Command::detached`] is the chain's: one stage that
/// ends what it started ends it for all of them.
#[derive(Debug, Clone)]
pub struct Pipeline {
    /// The stages, in order. A chain with no stages is not a pipeline.
    pub stages: Vec<Command>,
    /// How long the whole chain may run before it is ended.
    pub deadline: Option<Duration>,
    /// Ends the chain as soon as whoever asked for the run asks it to stop.
    pub cancel: CancelToken,
    /// Ends the chain without asking first.
    ///
    /// An ordinary stop asks the chain to end and gives it a moment to do so,
    /// which is what lets a shell write its last line and remove its temporary
    /// files. A caller that has already waited, or that is stopping a chain
    /// which stopped listening, cancels this instead and the chain is killed at
    /// once. A token nobody cancels leaves the ordinary escalation in place.
    pub force: CancelToken,
    /// What the first stage reads on its standard input before it is closed.
    ///
    /// Nothing is not the same as nothing yet: a stage given no input reads a
    /// standard input that is already at its end, and a stage given empty input
    /// reads one that closes the moment it is opened. A shell that takes its
    /// script this way is told which of the two it is by whoever describes the
    /// run, and a command line long enough to refuse is never built.
    pub input: Option<Vec<u8>>,
}

impl Pipeline {
    /// A pipeline of `stages`, with no deadline and nothing to stop it.
    #[must_use]
    pub fn of(stages: Vec<Command>) -> Self {
        Self {
            stages,
            deadline: None,
            cancel: CancelToken::new(),
            force: CancelToken::new(),
            input: None,
        }
    }

    /// The same pipeline, with `input` written to the first stage and closed.
    #[must_use]
    pub fn fed_with(mut self, input: Vec<u8>) -> Self {
        self.input = Some(input);
        self
    }

    /// The same pipeline, ended if it is still running after `deadline`.
    #[must_use]
    pub const fn within(mut self, deadline: Duration) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// The same pipeline, ended as soon as `cancel` is cancelled.
    #[must_use]
    pub fn stopped_by(mut self, cancel: CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// The same pipeline, killed outright as soon as `force` is cancelled.
    #[must_use]
    pub fn killed_by(mut self, force: CancelToken) -> Self {
        self.force = force;
        self
    }

    /// The same pipeline, taking everything its stages started with it.
    #[must_use]
    pub fn ending_detached(mut self) -> Self {
        for stage in &mut self.stages {
            stage.detached = DetachedProcesses::Ended;
        }
        self
    }

    /// What becomes of what a stage started and let go of.
    #[must_use]
    pub fn detached(&self) -> DetachedProcesses {
        if self
            .stages
            .iter()
            .any(|stage| stage.detached == DetachedProcesses::Ended)
        {
            DetachedProcesses::Ended
        } else {
            DetachedProcesses::Kept
        }
    }
}

/// Something that can run a chain of commands and report what it produces as it
/// arrives.
///
/// Separate from [`ProcessSpawn`] because the two answer different questions. A
/// spawner runs one command and hands back everything it wrote once it is over;
/// this runs several wired together and reports as they write, which is what a
/// caller bounding output, showing a long run as it goes, or ending one early
/// has to have.
#[async_trait]
pub trait PipelineSpawn: Send + Sync {
    /// Starts every stage and hands back what they produce.
    ///
    /// # Errors
    ///
    /// Returns [`ProcessError`] when a stage cannot be launched. A stage that
    /// fails after the pipeline is running is reported on the stream instead.
    async fn start(&self, pipeline: Pipeline) -> Result<PipelineEvents, ProcessError>;
}

#[cfg(test)]
mod tests;
