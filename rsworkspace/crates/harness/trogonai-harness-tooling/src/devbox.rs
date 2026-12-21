//! Running a command somewhere that is not this machine.
//!
//! The controls are the ones a local run already answers to. A remote run can
//! be cancelled and can outlast its window exactly as a local one can, so it
//! reuses [`RunDeadline`] and reports the same [`TerminationCause`] rather than
//! growing a second vocabulary for the same two facts.

use trogonai_harness_host::CancelToken;

use crate::direct_run::{RunDeadline, TerminationCause};

/// What a remote sandbox reported about a command it ran.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DevboxCommandResult {
    /// The status the command exited with.
    pub exit_code: i64,
    /// Everything it wrote to standard output.
    pub stdout: String,
    /// Everything it wrote to standard error.
    pub stderr: String,
    /// How long it ran, when the sandbox measured that.
    pub duration_ms: Option<u64>,
}

/// How asking a remote sandbox to run something turned out.
pub type DevboxOutcome = trogonai_harness_host::ExecutionOutcome<DevboxCommandResult>;

/// Why a remote run was given up on before it answered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum DevboxError {
    /// The person asked for it to stop.
    #[error("the run was cancelled")]
    Cancelled,
    /// It outlasted the time it was given.
    #[error("the run outlasted the time it was given")]
    TimedOut,
    /// A reply did not establish whether the command ran.
    #[error("remote execution delivery is unknown; do not retry automatically")]
    DeliveryUnknown,
}

impl DevboxError {
    /// The local termination this remote one corresponds to.
    #[must_use]
    pub const fn cause(self) -> Option<TerminationCause> {
        match self {
            Self::Cancelled => Some(TerminationCause::Cancelled),
            Self::TimedOut => Some(TerminationCause::TimedOut),
            Self::DeliveryUnknown => None,
        }
    }
}

/// What may stop a remote run while it is still waiting.
#[derive(Debug, Clone, Default)]
pub struct DevboxControl {
    cancelled: Option<CancelToken>,
    deadline: RunDeadline,
}

impl DevboxControl {
    /// A run nothing will interrupt.
    #[must_use]
    pub fn uninterruptible() -> Self {
        Self::default()
    }

    /// The same controls, watching a flag the person can raise.
    #[must_use]
    pub fn with_cancellation(mut self, cancelled: CancelToken) -> Self {
        self.cancelled = Some(cancelled);
        self
    }

    /// The same controls, giving the run a window to finish in.
    #[must_use]
    pub const fn with_deadline(mut self, deadline: RunDeadline) -> Self {
        self.deadline = deadline;
        self
    }

    /// The flag a person can raise, when this run is watching one.
    #[must_use]
    pub const fn cancellation(&self) -> Option<&CancelToken> {
        self.cancelled.as_ref()
    }

    /// The window this run was given.
    #[must_use]
    pub const fn deadline(&self) -> RunDeadline {
        self.deadline
    }

    /// Whether anything can stop this run at all.
    ///
    /// A run nothing can interrupt does not need to be polled, which is what
    /// this answer is read for.
    #[must_use]
    pub const fn can_interrupt(&self) -> bool {
        self.cancelled.is_some() || self.deadline.has_window()
    }

    /// Why the run may not go on as of `now_ms`, if it may not.
    ///
    /// Cancellation is read first, because a person who asked for a stop is owed
    /// that answer even when the clock also ran out while they were asking.
    #[must_use]
    pub fn interruption(&self, now_ms: i64) -> Option<DevboxError> {
        if self.cancelled.as_ref().is_some_and(CancelToken::is_cancelled) {
            return Some(DevboxError::Cancelled);
        }
        if self.deadline.expired_at(now_ms) {
            return Some(DevboxError::TimedOut);
        }
        None
    }

    /// Refuses to go on when something says the run should stop.
    ///
    /// # Errors
    ///
    /// Returns [`DevboxError`] when the run was cancelled or has outlasted its
    /// window as of `now_ms`.
    pub fn check(&self, now_ms: i64) -> Result<(), DevboxError> {
        self.interruption(now_ms).map_or(Ok(()), Err)
    }
}

/// A remote sandbox a command can be handed to.
#[async_trait::async_trait]
pub trait DevboxProvider: Send + Sync {
    /// Runs `command` in `cwd`, giving up if the controls say to.
    ///
    /// # Errors
    ///
    /// Returns [`DevboxError`] when the run was cancelled or ran out of time. A
    /// missing executor is an outcome. An unreadable or missing reply is
    /// [`DevboxError::DeliveryUnknown`], which must never trigger local fallback.
    async fn execute(&self, command: &str, cwd: &str, control: &DevboxControl) -> Result<DevboxOutcome, DevboxError>;
}

#[cfg(test)]
mod tests;
