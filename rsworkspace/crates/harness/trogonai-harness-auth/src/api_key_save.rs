//! Saving an API key somebody pasted.

use trogonai_harness_host::trace_log;
use trogonai_harness_types::Credential;

use crate::api_key::{ApiKeyValidator, ApiKeyVerdict};
use crate::credentials::{CredentialResolver, SelectedCredential};
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::CredentialSource;

/// What a finished save left the caller with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SaveResult {
    /// Nothing was typed.
    Empty,
    /// The key was stored, and whether it became the credential in use.
    Saved {
        /// Whether the newly stored key took over from whatever was selected.
        adopted: bool,
    },
    /// Whoever checks keys said this is not one.
    GatewayRefused,
    /// Nobody could be asked whether it is a key.
    GatewayUnavailable,
    /// The credential store would not take it.
    StoreFailed,
    /// It was stored, and reading it back did not produce a credential.
    ReloadFailed,
}

/// What a finished save came back with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    /// Whoever checks keys said this is not one.
    GatewayRefused,
    /// Nobody could be asked whether it is a key.
    GatewayUnavailable,
    /// The credential store would not take it.
    StoreFailed,
    /// It was stored, and reading it back did not produce a credential.
    ReloadFailed,
    /// The key the store handed back.
    Loaded(Box<SelectedCredential>),
}

impl SaveOutcome {
    /// What the caller shows, given whether the credential was adopted.
    ///
    /// Adoption is the caller's business: it is the one holding whichever
    /// credential is currently in use, and the save has no opinion about
    /// replacing it.
    #[must_use]
    pub const fn to_result(&self, adopted: bool) -> SaveResult {
        match self {
            Self::GatewayRefused => SaveResult::GatewayRefused,
            Self::GatewayUnavailable => SaveResult::GatewayUnavailable,
            Self::StoreFailed => SaveResult::StoreFailed,
            Self::ReloadFailed => SaveResult::ReloadFailed,
            Self::Loaded(_) => SaveResult::Saved { adopted },
        }
    }
}

/// Checks a key, stores it, and reads it back.
///
/// A key that was stored but comes back as some other source is reported as
/// [`SaveOutcome::ReloadFailed`] rather than adopted. The store answering with
/// a credential from somewhere else means the write did not land where the read
/// looks, and using it would leave a person believing a key is saved that is
/// not.
pub async fn save_api_key(
    validator: &dyn ApiKeyValidator,
    resolver: &CredentialResolver<'_>,
    api_key: &Credential,
    cancel: &CancelToken,
) -> SaveOutcome {
    match validator.validate(api_key).await {
        ApiKeyVerdict::Accepted => {}
        ApiKeyVerdict::Refused => return SaveOutcome::GatewayRefused,
        ApiKeyVerdict::Unavailable => return SaveOutcome::GatewayUnavailable,
    }

    if let Err(error) = resolver.store_api_key(api_key).await {
        trace_log!(resolver.tracer(), "auth", "api key save failed step=store err={error}");
        return SaveOutcome::StoreFailed;
    }

    let loaded = match resolver.load_source(CredentialSource::StoredKey, cancel).await {
        Ok(loaded) => loaded,
        Err(error) => {
            trace_log!(
                resolver.tracer(),
                "auth",
                "api key save failed step=reload err={}",
                error.name()
            );
            return SaveOutcome::ReloadFailed;
        }
    };

    match loaded {
        Some(credential) if credential.source == CredentialSource::StoredKey => {
            SaveOutcome::Loaded(Box::new(credential))
        }
        _ => SaveOutcome::ReloadFailed,
    }
}

#[cfg(test)]
mod tests;
