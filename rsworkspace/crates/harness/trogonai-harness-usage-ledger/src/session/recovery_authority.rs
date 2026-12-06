//! Whether a resumed turn still speaks with the credential that earned its checkpoint.

use trogonai_harness_types::{CredentialAccountId, CredentialAuthority, CredentialSource};

/// Whether the credential in hand matches what a checkpoint recorded.
#[must_use]
pub fn recovery_credential_authority_matches(
    expected_source: Option<CredentialSource>,
    expected_identity: Option<CredentialAuthority>,
    source: Option<CredentialSource>,
    account_id: Option<&CredentialAccountId>,
) -> bool {
    let Some(expected_source) = expected_source else {
        return false;
    };
    let Some(expected_identity) = expected_identity else {
        return false;
    };
    let Some(current_source) = source else {
        return false;
    };
    if current_source != expected_source {
        return false;
    }
    let Some(current_identity) = CredentialAuthority::derive(current_source, account_id) else {
        return false;
    };
    current_identity == expected_identity
}

/// Whether recovery must refuse to continue under the credential now available.
#[must_use]
pub fn should_reject_recovery_authority(
    history_only: bool,
    outstanding_reservation: bool,
    consumed_provider_attempts: u64,
    expected_source: Option<CredentialSource>,
    expected_identity: Option<CredentialAuthority>,
    source: Option<CredentialSource>,
    account_id: Option<&CredentialAccountId>,
) -> bool {
    if history_only {
        return true;
    }
    let provider_may_have_received_request = outstanding_reservation || consumed_provider_attempts > 0;
    provider_may_have_received_request
        && !recovery_credential_authority_matches(expected_source, expected_identity, source, account_id)
}

#[cfg(test)]
mod tests;
