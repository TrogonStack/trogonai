//! The name a caller gives an execution.

use serde::{Deserialize, Serialize};
use thiserror::Error;

mod constants;
pub use constants::MAX_OPERATION_ID_BYTES;

/// Validated stable caller identity.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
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

impl TryFrom<String> for OperationId {
    type Error = InvalidOperationIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl From<OperationId> for String {
    fn from(id: OperationId) -> Self {
        id.0
    }
}

#[cfg(test)]
mod tests;
