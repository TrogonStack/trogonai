//! Unit tests for the `entry::provider_auth` module.

use trogonai_harness_auth::{GrantError, OAuthError, PollError, SignInError};

use super::*;

#[test]
fn an_oauth_denial_from_sign_in_is_authorization_denied_not_a_generic_failure() {
    let abort = SignInAbort::Wait(SignInError::Grant(GrantError::OAuth(OAuthError::AccessDenied)));
    assert_eq!(
        provider_login_failure_from_abort(&abort),
        ProviderLoginFailure::AuthorizationDenied
    );
}

#[test]
fn a_device_code_timeout_from_sign_in_is_authorization_expired() {
    let abort = SignInAbort::Wait(SignInError::Poll(PollError::TimedOut));
    assert_eq!(
        provider_login_failure_from_abort(&abort),
        ProviderLoginFailure::AuthorizationExpired
    );
}
