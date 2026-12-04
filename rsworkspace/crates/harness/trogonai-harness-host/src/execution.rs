//! Command execution whose delivery and isolation boundaries are explicit.

use async_trait::async_trait;

use crate::{CancelToken, Command, ProcessOutput};

/// What an executor knows about delivery, independently of the result format.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionOutcome<T> {
    /// The executor accepted the command and supplied its result.
    Ran(T),
    /// No executor exists and no command was submitted.
    NotThere,
    /// The executor proves it never accepted this request.
    RequestNotDelivered,
}

/// Failures which must never be interpreted as permission to execute elsewhere.
#[derive(Debug, thiserror::Error)]
pub enum ExecutionError {
    /// The owner asked the run to stop.
    #[error("execution cancelled")]
    Cancelled,
    /// The run exhausted its configured time allowance.
    #[error("execution timed out")]
    TimedOut,
    /// The command might have run, but no trustworthy result arrived.
    #[error("execution delivery is unknown: {0}; do not retry automatically")]
    DeliveryUnknown(String),
    /// The request violates the selected backend's boundary.
    #[error("execution refused: {0}")]
    Refused(String),
    /// The command exceeded the output bound and was stopped.
    #[error("execution output exceeded the byte limit")]
    OutputLimit,
}

/// One bounded execution, including cancellation independent of stdin.
#[derive(Debug, Clone)]
pub struct ExecutionRequest {
    /// The executable and arguments in the selected environment.
    pub command: Command,
    /// Ends the command and releases the environment's resources.
    pub cancel: CancelToken,
    /// Maximum combined stdout and stderr bytes retained by the caller.
    pub output_limit: usize,
}

/// An execution environment selected by the embedding application.
///
/// Even a confirmed non-delivery does not authorize leaving an isolation
/// boundary. Any fallback policy belongs to the caller, never this trait.
#[async_trait]
pub trait ExecutionBackend: Send + Sync {
    /// Executes a request without falling back to another environment.
    async fn execute(&self, request: ExecutionRequest) -> Result<ExecutionOutcome<ProcessOutput>, ExecutionError>;
}
