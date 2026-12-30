use super::PreconditionConflictError;
use crate::{OverloadedError, UnauthorizedError};

/// Why the runtime could not admit a command for execution.
#[derive(Debug, thiserror::Error)]
pub enum AdmissionError {
    /// The limiter had no capacity.
    #[error("{0}")]
    Overloaded(#[source] OverloadedError),
    /// The principal was missing or the authorizer refused the command.
    #[error("{0}")]
    Unauthorized(#[source] UnauthorizedError),
    /// The caller's write condition conflicts with the command or observed stream.
    #[error("{0}")]
    PreconditionConflict(#[source] PreconditionConflictError),
}
