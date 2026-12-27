use std::fmt;

use serde::{Deserialize, Serialize};

/// The opaque session identifier carried by the Agent Vault bind request.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct VaultSessionId(String);

impl VaultSessionId {
    pub const MAX_BYTES: usize = 128;

    pub fn new(value: impl Into<String>) -> Result<Self, VaultSessionIdError> {
        let value = value.into();
        if value.trim().is_empty() || value.len() > Self::MAX_BYTES || value.chars().any(char::is_control) {
            return Err(VaultSessionIdError);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for VaultSessionId {
    type Error = VaultSessionIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

impl fmt::Debug for VaultSessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("VaultSessionId(..)")
    }
}

#[derive(Debug, Clone, Eq, PartialEq, thiserror::Error)]
#[error("vault_binding.session_id must be nonblank, at most 128 bytes and contain no control characters")]
pub struct VaultSessionIdError;
