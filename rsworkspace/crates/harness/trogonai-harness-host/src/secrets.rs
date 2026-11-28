//! Credential storage and URL launching.

use async_trait::async_trait;

use crate::process::ExitStatus;

/// A failed credential operation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SecretError {
    /// The stored value could not be read back.
    #[error("stored credential is unreadable")]
    Unreadable,
    /// The backend refused to store the value at the required security level.
    #[error("credential store is insecure")]
    Insecure,
    /// Writing failed.
    #[error("credential write failed: {0}")]
    WriteFailed(String),
}

/// Whether a credential exists, without exposing its bytes.
///
/// Mirrors `host.SecretStorePresence`. No secret value crosses this host
/// boundary to answer it: a caller that only needs to know whether a key is
/// configured must not be handed the key to find out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretStorePresence {
    /// A credential is stored under the key and can be read.
    Present,
    /// Nothing is stored under the key.
    Missing,
    /// Presence could not be determined, for a reason distinct from absence.
    Unavailable,
}

/// Where credentials live.
///
/// Mirrors `host.SecretStore`: the native implementation is the OS keychain, the
/// WASM one delegates to the JS host.
#[async_trait]
pub trait SecretStore: Send + Sync {
    /// Human-readable backend name, shown by `trogonai-agent doctor`.
    fn backend_label(&self) -> &str;

    /// Whether the host has turned credential storage off.
    fn is_disabled(&self) -> bool {
        false
    }

    /// Reports only whether a credential is stored under `key`. No secret bytes
    /// are returned or transferred across this host boundary.
    ///
    /// Defaults to [`SecretStorePresence::Unavailable`], mirroring
    /// `host.SecretStore`'s default `presence_fn`: a backend that has not said
    /// otherwise cannot tell, which is a different answer from `Missing`.
    async fn presence(&self, _key: &str) -> SecretStorePresence {
        SecretStorePresence::Unavailable
    }

    /// Loads a credential, or `None` when nothing is stored under the key.
    async fn load(&self, key: &str) -> Result<Option<String>, SecretError>;

    /// Stores a credential.
    async fn store(&self, key: &str, value: &str) -> Result<(), SecretError>;

    /// Deletes a credential.
    async fn delete(&self, key: &str) -> Result<(), SecretError>;

    /// Asks the host to collect a credential and store it, without the value
    /// passing through here.
    ///
    /// Reports `false` when the host has no way to ask, leaving the caller to
    /// prompt and call [`SecretStore::store`] itself. The two paths exist so a
    /// host that can keep a secret out of this process entirely is never made to
    /// hand it over just to have it written back.
    async fn store_interactive(&self, _key: &str) -> Result<bool, SecretError> {
        Ok(false)
    }
}

/// What came of asking the platform to open something.
///
/// Returning it instead means a caller that wants to say why the link did not open can, and a
/// caller that only wants to know whether to show a copy-the-link fallback still asks one
/// question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LaunchOutcome {
    /// The launcher ran and reported success.
    Opened,
    /// The launcher ran and did not open anything.
    Ended(ExitStatus),
    /// The launcher could not be started at all.
    NotLaunched,
    /// This platform has no launcher to run.
    Unsupported,
}

impl LaunchOutcome {
    /// Whether the URL was opened, which is the whole of what
    /// [`UrlOpener::open`] answers.
    #[must_use]
    pub fn opened(self) -> bool {
        matches!(self, Self::Opened)
    }
}

/// Opens URLs in whatever the host considers a browser.
#[async_trait]
pub trait UrlOpener: Send + Sync {
    /// Hands the host something to open, and reports how the attempt ended.
    ///
    /// A URL is the usual thing, and a file path is the other one: both are a
    /// string the platform launcher decides what to do with, and asking a second
    /// question would give the same answer through the same command.
    async fn launch(&self, target: &str) -> LaunchOutcome;

    /// Attempts to open a URL, reporting `false` when the host cannot, so
    /// callers keep a copy-the-link fallback available rather than treating it as
    /// an error.
    async fn open(&self, url: &str) -> bool {
        self.launch(url).await.opened()
    }
}

/// A store that holds nothing, for hosts without credential storage.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoSecretStore;

#[async_trait]
impl SecretStore for NoSecretStore {
    fn backend_label(&self) -> &str {
        "none"
    }

    fn is_disabled(&self) -> bool {
        true
    }

    /// Mirrors `unavailable_secret_store`'s `missingSecretStorePresence`: a host
    /// with no credential storage at all can still say, with certainty, that
    /// nothing is stored.
    async fn presence(&self, _key: &str) -> SecretStorePresence {
        SecretStorePresence::Missing
    }

    async fn load(&self, _key: &str) -> Result<Option<String>, SecretError> {
        Ok(None)
    }

    async fn store(&self, _key: &str, _value: &str) -> Result<(), SecretError> {
        Err(SecretError::WriteFailed("no credential store".into()))
    }

    async fn delete(&self, _key: &str) -> Result<(), SecretError> {
        Ok(())
    }
}

/// A launcher that always declines.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoUrlOpener;

#[async_trait]
impl UrlOpener for NoUrlOpener {
    async fn launch(&self, _target: &str) -> LaunchOutcome {
        LaunchOutcome::Unsupported
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_credential_storage_reports_a_key_missing_rather_than_unavailable() {
        let presence = futures_executor::block_on(NoSecretStore.presence("api_key"));
        assert_eq!(presence, SecretStorePresence::Missing);
    }

    #[test]
    fn a_store_that_cannot_prompt_says_so_rather_than_failing() {
        let asked = futures_executor::block_on(NoSecretStore.store_interactive("api_key"));
        assert!(
            matches!(asked, Ok(false)),
            "a caller that can prompt itself needs a no, not an error"
        );
    }
}
