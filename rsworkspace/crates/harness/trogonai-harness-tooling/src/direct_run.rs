//! What a command that runs without a terminal runs in, and how it ends.
//!
//! A direct run has three readers racing to say why it stopped, and only one of
//! them is right. A reader that hit the output limit and a reader whose pipe
//! broke both have a reason, but if the person cancelled or the clock ran out
//! then that is the reason, whichever reader noticed first.

use std::time::{Duration, UNIX_EPOCH};

use trogonai_harness_host::Clock;
use trogonai_harness_host::process::ExitStatus;
use trogonai_harness_permissions::command_effect::{DirectReadOnlyPlan, EnvironmentProfile};

use crate::command_contract::{CommandResultSnapshot, CommandStatus, RunCommandResult, format_command_result};

mod constants;
use constants::{BASIC_READ_ONLY, GIT_READ_ONLY};

/// Every variable a stage running under `profile` is given, and nothing else.
///
/// The environment is replaced rather than extended, so a stage sees the same
/// locale and the same search path wherever the runtime was started from. The git
/// profile adds what stops read-only inspection from reading a machine's
/// configuration, taking a lock, prompting for a password, paging, or fetching
/// the objects a partial clone left behind through the transport its own config
/// names.
#[must_use]
pub const fn environment_for_profile(profile: EnvironmentProfile) -> &'static [(&'static str, &'static str)] {
    match profile {
        EnvironmentProfile::BasicReadOnly => &BASIC_READ_ONLY,
        EnvironmentProfile::GitReadOnly => GIT_READ_ONLY,
    }
}

/// Why a direct run stopped before its command finished on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminationCause {
    /// The person asked for it to stop.
    Cancelled,
    /// It outlasted the time it was given.
    TimedOut,
    /// It wrote more than the run was allowed to keep.
    OutputLimit,
    /// A reader could not go on.
    OutputFailure,
}

/// The time a direct run is held to.
///
/// That is one state, and it is [`RunDeadline::none`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RunDeadline {
    window: Option<(i64, u64)>,
}

impl RunDeadline {
    /// A run with no deadline.
    #[must_use]
    pub const fn none() -> Self {
        Self { window: None }
    }

    /// A run started at `started_ms` and given `timeout_ms` to finish.
    #[must_use]
    pub const fn new(started_ms: i64, timeout_ms: u64) -> Self {
        Self {
            window: Some((started_ms, timeout_ms)),
        }
    }

    /// Whether the run was given a window at all.
    #[must_use]
    pub const fn has_window(self) -> bool {
        self.window.is_some()
    }

    /// How much of the window is still to run as of `now_ms`.
    ///
    /// A run with no window has no answer, which is not the same as an answer of
    /// no time left.
    #[must_use]
    pub const fn left_at(self, now_ms: i64) -> Option<Duration> {
        let Some((started_ms, timeout_ms)) = self.window else {
            return None;
        };
        let left = timeout_ms as i64 - (now_ms - started_ms);
        Some(Duration::from_millis(if left <= 0 { 0 } else { left as u64 }))
    }

    /// Whether the run has outlasted its window as of `now_ms`.
    #[must_use]
    pub const fn expired_at(self, now_ms: i64) -> bool {
        let Some((started_ms, timeout_ms)) = self.window else {
            return false;
        };
        now_ms - started_ms >= timeout_ms as i64
    }
}

/// What a run's own controls say about whether it may keep going.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct RunControl {
    /// Whether the person has asked for the run to stop.
    pub cancelled: bool,
    /// Whether the run has outlasted the time it was given.
    pub deadline_expired: bool,
}

impl RunControl {
    /// Why the run may not continue, if it may not.
    ///
    /// Cancellation is read first because a person who asked for a stop is owed that answer
    /// even if the clock also ran out while they were asking.
    #[must_use]
    pub const fn interruption(self) -> Option<TerminationCause> {
        if self.cancelled {
            Some(TerminationCause::Cancelled)
        } else if self.deadline_expired {
            Some(TerminationCause::TimedOut)
        } else {
            None
        }
    }
}

/// Why a direct run stopped, decided once and not revised.
///
/// The lock and the stopping flag are gone: what they protect is one decision, and here that
/// decision is a value the caller owns. Whether the run is stopping is whether it has a cause.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Termination {
    cause: Option<TerminationCause>,
}

impl Termination {
    /// A run that has not stopped.
    #[must_use]
    pub const fn running() -> Self {
        Self { cause: None }
    }

    /// Records why a reader stopped, unless the run already stopped.
    ///
    /// A reader reports what it noticed, but a run that was cancelled or that
    /// outlasted its window stopped for that reason instead: the reader's
    /// broken pipe is a consequence of the stop, not the cause of it.
    pub const fn commit(&mut self, reported: TerminationCause, control: RunControl) {
        if self.cause.is_some() {
            return;
        }
        self.cause = Some(match control.interruption() {
            Some(interruption) => interruption,
            None => reported,
        });
    }

    /// Why the run stopped, once something has stopped it.
    #[must_use]
    pub const fn cause(self) -> Option<TerminationCause> {
        self.cause
    }

    /// Whether every reader should wind down.
    #[must_use]
    pub const fn is_stopping(self) -> bool {
        self.cause.is_some()
    }
}

/// The wall clock as the milliseconds a deadline is counted in.
///
/// A clock from before the epoch is read as the epoch: a deadline is a
/// difference between two of these readings, and there is no machine whose
/// clock is wrong in that direction and right about anything else.
#[must_use]
pub fn now_ms(clock: &dyn Clock) -> i64 {
    clock
        .now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

/// How long a run took, as a duration rather than as two instants.
///
/// A clock that went backwards between the two readings is reported as no time
/// at all rather than as a negative duration.
#[must_use]
pub const fn elapsed_ms(started_ms: i64, finished_ms: i64) -> u64 {
    if finished_ms <= started_ms {
        return 0;
    }
    (finished_ms - started_ms) as u64
}

/// How a completed process ended, in the vocabulary a result is reported in.
///
/// A host here reports one of two things about a process it waited for, so that arm has nothing
/// to carry it.
#[must_use]
pub const fn foreground_status(status: ExitStatus) -> CommandStatus {
    match status {
        ExitStatus::Code(code) => CommandStatus::ExitCode(code as i64),
        ExitStatus::Signal(signal) => CommandStatus::Signal(signal.unsigned_abs()),
    }
}

/// What one direct run produced, in the two shapes anything downstream reads.
///
/// The projected text is what the model is shown; the byte counts are what the
/// command actually wrote, so a result that was trimmed still says how much
/// there was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirectRunReport {
    /// How the pipeline's last stage ended.
    pub status: ExitStatus,
    /// The projected standard output.
    pub stdout: String,
    /// The projected standard error.
    pub stderr: String,
    /// How much the command wrote to standard output.
    pub stdout_bytes: usize,
    /// How much the command wrote to standard error.
    pub stderr_bytes: usize,
    /// How long the run took.
    pub duration_ms: u64,
}

/// Renders a finished direct run the way every other finished command is
/// rendered.
///
/// A direct run is reported by the same envelope as a run that went through a shell, because
/// the model is being told what a command did, not how the runtime chose to run it.
#[must_use]
pub fn direct_result(plan: &DirectReadOnlyPlan, report: &DirectRunReport) -> RunCommandResult {
    format_command_result(&CommandResultSnapshot {
        command: plan.command.clone(),
        cwd: plan.cwd.clone(),
        status: foreground_status(report.status),
        stdout_display: report.stdout.clone(),
        stderr_display: report.stderr.clone(),
        stdout_bytes: report.stdout_bytes,
        stderr_bytes: report.stderr_bytes,
        output_incomplete: false,
        duration_ms: Some(report.duration_ms),
    })
}
