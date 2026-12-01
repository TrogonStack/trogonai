//! Host-owned admission for caller-identified executions.

use async_trait::async_trait;
use serde_json::Value;
use thiserror::Error;
use trogonai_harness_types::ContentHash;

mod constants;
pub use constants::MAX_OPERATION_ID_BYTES;

/// Validated stable caller identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct OperationId(String);

impl OperationId {
    /// Validates and owns an identifier.
    pub fn new(value: impl Into<String>) -> Result<Self, InvalidOperationIdError> {
        let value = value.into();
        if value.is_empty()
            || value.len() > MAX_OPERATION_ID_BYTES
            || value.chars().any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(InvalidOperationIdError);
        }
        Ok(Self(value))
    }

    #[must_use]
    /// Returns the validated text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An operation id was not a safe bounded key.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
#[error("operation id must be 1..={MAX_OPERATION_ID_BYTES} bytes without whitespace or controls")]
pub struct InvalidOperationIdError;

/// Protocol response retained for terminal replay.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutionTerminal {
    /// Successful response value.
    Result(Value),
    /// Failed response.
    Error {
        /// Protocol error code.
        code: i64,
        /// Stable error detail.
        message: String,
    },
}

/// Authoritative admission decision.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExecutionAdmission {
    /// Execute a newly accepted operation.
    Execute,
    /// Resume an unfinished operation whose prior claim ended.
    Resume,
    /// Replay a completed operation.
    Terminal(ExecutionTerminal),
    /// A live owner still holds the operation.
    Active,
    /// The id names different input.
    Conflict,
}

/// Recovery expected after a policy failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExecutionPolicyDisposition {
    /// Retry against the same owner.
    Retry,
    /// Reopen authoritative session state.
    Reopen,
    /// The request cannot succeed unchanged.
    Fatal,
}

/// Failure returned by execution persistence.
#[derive(Clone, Debug, Error, PartialEq, Eq)]
#[error("{message}")]
pub struct ExecutionPolicyError {
    /// Stable failure detail.
    pub message: String,
    /// Recovery expected from the caller.
    pub disposition: ExecutionPolicyDisposition,
}

/// Host-owned persistence and fencing for identified executions.
#[async_trait(?Send)]
pub trait ExecutionPolicy {
    /// Claims or replays an operation.
    async fn admit(
        &self,
        operation_id: &OperationId,
        fingerprint: ContentHash,
    ) -> Result<ExecutionAdmission, ExecutionPolicyError>;

    /// Commits a terminal response before acknowledgement.
    async fn complete(
        &self,
        operation_id: &OperationId,
        fingerprint: ContentHash,
        terminal: ExecutionTerminal,
    ) -> Result<(), ExecutionPolicyError>;

    /// Releases an unfinished live claim.
    async fn release(&self, operation_id: &OperationId);
}

#[cfg(test)]
mod tests;
