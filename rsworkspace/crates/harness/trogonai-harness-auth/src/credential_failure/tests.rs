use trogonai_harness_host::HostFailureError;

use super::*;

#[test]
fn refresh_failures_keep_the_repair_and_retry_semantics_the_contract_pins() {
    let cases = [
        (
            CredentialError::Session(StoreError::InvalidAccountId(
                trogonai_harness_types::CredentialAccountIdError,
            )),
            CredentialFailureReason::InvalidCredential,
            false,
        ),
        (
            CredentialError::OAuth(OAuthError::InvalidGrant),
            CredentialFailureReason::InvalidCredential,
            false,
        ),
        (
            CredentialError::NoRefreshToken,
            CredentialFailureReason::InvalidCredential,
            false,
        ),
        (
            CredentialError::Session(StoreError::Unreadable(HostFailureError::NotFound)),
            CredentialFailureReason::InvalidStorage,
            false,
        ),
        (
            CredentialError::SessionCleanupUncertain,
            CredentialFailureReason::PersistenceUncertain,
            false,
        ),
        (
            CredentialError::AccountChanged,
            CredentialFailureReason::AuthorityChanged,
            false,
        ),
        (
            CredentialError::OAuth(OAuthError::Transport(crate::transport::TransportError::Failed(
                "connection reset".into(),
            ))),
            CredentialFailureReason::TemporaryUnavailable,
            true,
        ),
    ];

    for (error, expected_reason, expected_retryable) in cases {
        let failure = classify_credential_failure(CredentialSource::TrogonaiLogin, &error);
        assert_eq!(failure.source(), CredentialSource::TrogonaiLogin);
        assert_eq!(failure.reason(), expected_reason);
        assert_eq!(failure.retryable(), expected_retryable);
    }
}

#[test]
fn storage_failures_are_not_sign_in_recovery_for_any_subscription_route() {
    for source in [
        CredentialSource::TrogonaiLogin,
        CredentialSource::ChatgptSubscription,
        CredentialSource::GrokSubscription,
    ] {
        for error in [
            CredentialError::StorageUnavailable,
            CredentialError::Secrets(SecretError::Unreadable),
            CredentialError::Session(StoreError::Profile(DurableError::PathUnsafe)),
        ] {
            let failure = classify_credential_failure(source, &error);
            assert_eq!(
                failure.reason(),
                CredentialFailureReason::InvalidStorage,
                "{source:?} {error:?}"
            );
        }
    }
}
