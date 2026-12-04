//! Asking whoever knows whether an API key is a real one.
//!
//! The seam exists because only a host can check: it means asking the gateway.
//! The core decides that a key is worth checking and what to do about each of
//! the three answers, which is the part worth testing without a network.

use async_trait::async_trait;
use trogonai_harness_types::Credential;

/// What checking a key concluded.
///
/// Three answers, not two. A key that could not be checked is not a key that
/// failed: refusing to store an unchecked key would make an offline machine
/// impossible to configure, and storing a refused one makes every later request
/// fail with an error nobody can connect back to the moment it was pasted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApiKeyVerdict {
    /// The key works.
    Accepted,
    /// The key was checked and is not a key.
    Refused,
    /// Nobody could be asked.
    Unavailable,
}

/// Whoever can tell a real API key from a mistyped one.
#[async_trait]
pub trait ApiKeyValidator: Send + Sync {
    /// Checks one key.
    ///
    /// Answers rather than failing: a validator that cannot reach anyone reports
    /// [`ApiKeyVerdict::Unavailable`], which is a conclusion the caller acts on
    /// and not an error it has to invent a policy for.
    async fn validate(&self, api_key: &Credential) -> ApiKeyVerdict;
}

/// A validator for a host with nobody to ask.
///
/// Installed by the WASM core and by any build with no gateway client, so that a key pasted
/// there is stored unchecked rather than refused.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoApiKeyValidator;

#[async_trait]
impl ApiKeyValidator for NoApiKeyValidator {
    async fn validate(&self, _api_key: &Credential) -> ApiKeyVerdict {
        ApiKeyVerdict::Unavailable
    }
}

#[cfg(test)]
mod tests;
