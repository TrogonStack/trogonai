use std::fmt;

use crate::constants::MAX_OPAQUE_BYTES;

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
#[error("opaque Team identifier is invalid")]
pub struct OpaqueIdError;

/// Bounded opaque identifier shared by Team channel and work tool arguments.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OpaqueId(String);

impl OpaqueId {
    pub(crate) fn new(value: impl Into<String>) -> Result<Self, OpaqueIdError> {
        let value = value.into();
        if value.is_empty()
            || value.trim() != value.as_str()
            || value.len() > MAX_OPAQUE_BYTES
            || value.chars().any(char::is_control)
        {
            return Err(OpaqueIdError);
        }
        Ok(Self(value))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }

    pub(crate) fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for OpaqueId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OpaqueId")
            .field("utf8_bytes", &self.0.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
