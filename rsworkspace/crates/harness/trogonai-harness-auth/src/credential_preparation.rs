//! Resolving one provider credential before a route is activated.

use trogonai_harness_types::{CredentialAccountId, CredentialSource, ProviderId, TeamId, UnixMillis};

use crate::credential_failure::{CredentialFailure, classify_credential_failure};
use crate::credential_types::{
    CredentialError, LoadFailure, Resolution, SelectedCredential, StoredKeyReadStatus, TrogonaiLoginReadStatus,
    source_refreshable,
};
use crate::provider_catalog::{self, ProviderEntry};
use crate::request_path::note_request_path_credential_verified;

/// Why preparing a provider credential failed instead of asking for sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CredentialPreparationError {
    /// The place credentials are kept cannot be read or written safely.
    #[error("saved credential storage is unavailable")]
    StorageUnavailable,
    /// Renewing may work on a later try without signing in again.
    #[error("credential refresh is temporarily unavailable")]
    TemporarilyUnavailable,
    /// A refresh may have landed or not; the session cannot be trusted yet.
    #[error("credential could not be saved")]
    PersistenceUncertain,
    /// The account or team behind the credential changed underneath the session.
    #[error("the credential account or team changed")]
    AuthorityChanged,
}

/// Whether selecting a provider route changed the credential in use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderCredentialSelection {
    /// The route already matched the credential in use, or auth is host-managed.
    Unchanged,
    /// A stored credential for the route was adopted.
    Selected,
    /// Nothing was stored for the route.
    Missing,
    /// Reading what was stored failed.
    Failed(LoadFailure),
}

/// The source a provider preparation will ask for.
///
/// Non-gateway routes always use that route's login source. On the gateway,
/// `preferred` is honored only when the gateway route authorizes it.
#[must_use]
pub fn requested_source(provider: ProviderId, preferred: Option<CredentialSource>) -> Option<CredentialSource> {
    if provider != ProviderId::Gateway {
        return Some(
            ProviderEntry::of(provider)
                .map(|entry| entry.login_source)
                .unwrap_or(CredentialSource::Configured),
        );
    }
    preferred.filter(|source| provider.authorizes_credential(Some(*source)))
}

/// Maps a classified failure to a preparation error, when one exists.
///
/// An invalid credential is not a preparation error: the caller should treat
/// that as needing sign-in rather than as a fault to report.
#[must_use]
pub const fn preparation_error(failure: CredentialFailure) -> Option<CredentialPreparationError> {
    match failure.reason() {
        crate::credential_failure::CredentialFailureReason::InvalidCredential => None,
        crate::credential_failure::CredentialFailureReason::InvalidStorage => {
            Some(CredentialPreparationError::StorageUnavailable)
        }
        crate::credential_failure::CredentialFailureReason::TemporaryUnavailable => {
            Some(CredentialPreparationError::TemporarilyUnavailable)
        }
        crate::credential_failure::CredentialFailureReason::PersistenceUncertain => {
            Some(CredentialPreparationError::PersistenceUncertain)
        }
        crate::credential_failure::CredentialFailureReason::AuthorityChanged => {
            Some(CredentialPreparationError::AuthorityChanged)
        }
    }
}

/// What to tell a person about a preparation error.
#[must_use]
pub const fn preparation_failure_notice(error: CredentialPreparationError) -> Option<&'static str> {
    match error {
        CredentialPreparationError::StorageUnavailable => {
            Some("Saved credential storage is unavailable. Check the saved credential, then retry.")
        }
        CredentialPreparationError::TemporarilyUnavailable => {
            Some("Credential refresh is temporarily unavailable. Retry shortly.")
        }
        CredentialPreparationError::PersistenceUncertain => {
            Some("Credential could not be saved. Check authentication storage before signing in again.")
        }
        CredentialPreparationError::AuthorityChanged => {
            Some("The credential account or team changed. Review authentication before retrying.")
        }
    }
}

/// A secret-free sentence shared by activation surfaces.
#[must_use]
pub fn preparation_failure_text(provider: ProviderId, error: &CredentialError) -> String {
    let login_source = ProviderEntry::of(provider)
        .map(|entry| entry.login_source)
        .unwrap_or(CredentialSource::Configured);
    let failure = classify_credential_failure(login_source, error);
    if let Some(error) = preparation_error(failure) {
        let notice = preparation_failure_notice(error).expect("preparation errors name a notice for a person");
        return format!("{}: {notice}", provider_catalog::label(&provider));
    }
    format!("{} requires a new sign-in.", provider_catalog::label(&provider))
}

/// The same sentence when the caller already holds a preparation error.
#[must_use]
pub fn preparation_failure_text_for_error(provider: ProviderId, error: CredentialPreparationError) -> String {
    let notice = preparation_failure_notice(error).expect("preparation errors name a notice for a person");
    format!("{}: {notice}", provider_catalog::label(&provider))
}

/// Finishes preparation from one resolution.
///
/// Takes the credential out of `resolution` when it is usable for `provider`.
pub fn prepare_resolved_credential(
    provider: ProviderId,
    now: UnixMillis,
    resolution: &mut Resolution,
) -> Result<Option<SelectedCredential>, CredentialPreparationError> {
    let Some(credential) = resolution.credential.take() else {
        if let Some(failure) = resolution.failure.as_ref() {
            if let Some(error) = preparation_error(classify_credential_failure(failure.source, &failure.error)) {
                return Err(error);
            }
            return Ok(None);
        }
        if matches!(resolution.trogonai_login_status, TrogonaiLoginReadStatus::Unavailable)
            || matches!(resolution.stored_key_status, StoredKeyReadStatus::Unavailable)
        {
            return Err(CredentialPreparationError::StorageUnavailable);
        }
        return Ok(None);
    };

    if credential_blocks_preparation(provider, &credential, now) {
        return Ok(None);
    }
    if source_refreshable(credential.source) {
        note_request_path_credential_verified(credential.source, now);
    }
    Ok(Some(credential))
}

fn credential_blocks_preparation(provider: ProviderId, credential: &SelectedCredential, now: UnixMillis) -> bool {
    if credential.token.expose().is_empty()
        && !(matches!(provider, ProviderId::Configured(_)) && credential.source == CredentialSource::Configured)
    {
        return true;
    }
    if !provider.authorizes_credential(Some(credential.source)) {
        return true;
    }
    if credential.needs_refresh_at(now) {
        return true;
    }
    if credential.source == CredentialSource::TrogonaiLogin {
        let Some(team) = credential.gateway_team() else {
            return true;
        };
        if TeamId::parse(team).is_err() {
            return true;
        }
    }
    if matches!(provider, ProviderId::Codex | ProviderId::Grok) {
        let Some(account) = credential.account_id() else {
            return true;
        };
        if CredentialAccountId::parse(account).is_err() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests;
