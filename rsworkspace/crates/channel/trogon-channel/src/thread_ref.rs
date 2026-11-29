#[cfg(test)]
mod tests;

use serde::{Deserialize, Deserializer, Serialize};

use crate::endpoint::EndpointError;
use crate::safe_token::SafeToken;

/// A thread within an endpoint's chat, on a platform where one chat holds many
/// separate exchanges (a Slack thread, named by its root message). Each thread
/// is its own conversation: its own agent session, its own lane, its own
/// `/new`. Part of a KV key, so it is held to the same token rules as an
/// endpoint's parts.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(transparent)]
pub struct ThreadRef(SafeToken);

impl ThreadRef {
    pub fn new(reference: impl Into<String>) -> Result<Self, EndpointError> {
        Ok(Self(SafeToken::new(reference)?))
    }

    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A thread named by a number (a timestamp, a platform's thread id), which is
/// always a valid token.
impl From<u64> for ThreadRef {
    fn from(id: u64) -> Self {
        Self(SafeToken::from(id))
    }
}

impl std::fmt::Display for ThreadRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ThreadRef {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(String::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}
