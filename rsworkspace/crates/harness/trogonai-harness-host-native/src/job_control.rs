//! Suspending an interactive session to the shell job-control stop.

use signal_hook::consts::signal::SIGTSTP;
use signal_hook::low_level;
use trogonai_harness_host::job_control::{JobControl, JobControlError};

/// Job control for this process's own terminal session.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeJobControl;

impl NativeJobControl {
    /// This process's own terminal session.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl JobControl for NativeJobControl {
    fn suspend(&self) -> Result<(), JobControlError> {
        if !self.supports_job_control() {
            return Ok(());
        }
        low_level::raise(SIGTSTP).map_err(|error| JobControlError::Failed(error.to_string()))
    }
}
