//! How long a capture is allowed to take, and who can stop it.

use std::sync::Arc;
use std::time::SystemTime;

use trogonai_harness_host::{CancelToken, Clock};

/// Why a capture stopped before it finished.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CaptureAbandonedError {
    /// Somebody asked for the work to stop.
    #[error("the capture was cancelled")]
    Cancelled,
    /// The deadline passed while the work was still going.
    #[error("the capture ran past its deadline")]
    TimedOut,
}

impl CaptureAbandonedError {
    /// The stable label used in traces and persisted records.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Cancelled => "Cancelled",
            Self::TimedOut => "TimedOut",
        }
    }
}

/// A moment a capture must be finished by, and the clock that says when it is.
///
/// The clock travels with the deadline because the two are useless apart: a
/// timestamp nobody can compare against now is not a deadline.
#[derive(Clone)]
pub struct CaptureDeadline {
    clock: Arc<dyn Clock>,
    at: SystemTime,
}

impl CaptureDeadline {
    /// A deadline of `at`, read against `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>, at: SystemTime) -> Self {
        Self { clock, at }
    }

    /// Whether the moment has arrived.
    #[must_use]
    pub fn passed(&self) -> bool {
        self.clock.now() >= self.at
    }
}

impl std::fmt::Debug for CaptureDeadline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CaptureDeadline")
            .field("at", &self.at)
            .finish_non_exhaustive()
    }
}

/// What a capture is allowed to spend before it gives up.
#[derive(Clone, Debug, Default)]
pub struct CaptureBudget {
    cancel: Option<CancelToken>,
    deadline: Option<CaptureDeadline>,
}

impl CaptureBudget {
    /// A budget nothing bounds.
    #[must_use]
    pub fn unbounded() -> Self {
        Self::default()
    }

    /// The same budget, stoppable through `cancel`.
    #[must_use]
    pub fn cancelled_by(mut self, cancel: CancelToken) -> Self {
        self.cancel = Some(cancel);
        self
    }

    /// The same budget, ending at `deadline`.
    #[must_use]
    pub fn ending_at(mut self, deadline: CaptureDeadline) -> Self {
        self.deadline = Some(deadline);
        self
    }

    /// Whether the work may go on.
    pub fn check(&self) -> Result<(), CaptureAbandonedError> {
        if let Some(cancel) = &self.cancel
            && cancel.is_cancelled()
        {
            return Err(CaptureAbandonedError::Cancelled);
        }
        if let Some(deadline) = &self.deadline
            && deadline.passed()
        {
            return Err(CaptureAbandonedError::TimedOut);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
