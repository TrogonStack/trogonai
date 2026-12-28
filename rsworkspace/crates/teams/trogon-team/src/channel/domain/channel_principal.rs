use serde::{Deserialize, Serialize};

use super::super::ChannelError;

/// Stable caller identity supplied by the trusted host after admission.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ChannelPrincipal(String);

impl TryFrom<String> for ChannelPrincipal {
    type Error = ChannelError;
    fn try_from(value: String) -> Result<Self, ChannelError> {
        Self::new(value)
    }
}

impl ChannelPrincipal {
    pub fn new(value: impl Into<String>) -> Result<Self, ChannelError> {
        let value = value.into();
        if value.trim().is_empty() || value.len() > 1024 || value.chars().any(char::is_control) {
            return Err(ChannelError::InvalidPrincipal);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for ChannelPrincipal {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ChannelPrincipal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
