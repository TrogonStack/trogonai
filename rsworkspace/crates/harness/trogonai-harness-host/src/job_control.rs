//! Suspending an interactive session to the shell job-control stop.

use crate::Target;
use crate::abnormal_exit::supports_terminal_job_control;

/// Why a job-control stop could not be raised.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum JobControlError {
    /// This host does not offer terminal job control.
    #[error("this host does not offer terminal job control")]
    Unsupported,
    /// Raising the stop signal failed.
    #[error("the job-control stop could not be raised: {0}")]
    Failed(String),
}

/// Raises SIGTSTP after the caller has restored cooked terminal mode.
pub trait JobControl {
    /// Whether this host can stop and continue an interactive session.
    #[must_use]
    fn supports_job_control(&self) -> bool {
        supports_terminal_job_control(Target::current())
    }

    /// Stops this process until it receives SIGCONT.
    ///
    /// Returns immediately on hosts without job-control signals.
    ///
    /// # Errors
    ///
    /// Returns [`JobControlError::Failed`] when the stop signal could not be
    /// raised on a host that supports job control.
    fn suspend(&self) -> Result<(), JobControlError>;
}
