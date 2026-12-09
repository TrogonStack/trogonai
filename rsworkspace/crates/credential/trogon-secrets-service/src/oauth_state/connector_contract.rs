use trogon_connector_control::authorization_attempts::{CallbackStateVerifier, VerifiedCallbackState};
use trogon_connector_control::consent_redirect::{ConsentStateClaims, ConsentStateSigner};

use super::{OAuthStateClaims, OAuthStateError, OAuthStateKeyRingAdapter, VerifiedOAuthState};

impl From<ConsentStateClaims> for OAuthStateClaims {
    fn from(claims: ConsentStateClaims) -> Self {
        Self {
            attempt_id: claims.attempt_id,
            nonce_id: claims.nonce_id,
            audience: super::OAuthStateAudience {
                environment: claims.audience.environment,
                callback_host: claims.audience.callback_host,
            },
            expires_at: claims.expires_at,
            signing_key_version: claims.signing_key_version,
        }
    }
}

impl From<VerifiedOAuthState> for VerifiedCallbackState {
    fn from(verified: VerifiedOAuthState) -> Self {
        Self {
            attempt_id: verified.attempt_id,
            state_nonce_id: verified.nonce_id,
            state_signing_version: verified.signing_key_version,
        }
    }
}

impl ConsentStateSigner for OAuthStateKeyRingAdapter {
    type Error = OAuthStateError;

    async fn sign_state(&self, claims: ConsentStateClaims) -> Result<String, Self::Error> {
        self.sign(claims.into())
    }
}

impl CallbackStateVerifier for OAuthStateKeyRingAdapter {
    type Error = OAuthStateError;

    async fn verify(&self, state: &str) -> Result<Option<VerifiedCallbackState>, Self::Error> {
        Ok(OAuthStateKeyRingAdapter::verify(self, state)?.map(Into::into))
    }
}
