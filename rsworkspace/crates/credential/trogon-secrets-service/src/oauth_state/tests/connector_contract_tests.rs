use trogon_connector_control::authorization_attempts::CallbackStateVerifier;
use trogon_connector_control::consent_redirect::{ConsentStateAudience, ConsentStateClaims, ConsentStateSigner};

use super::*;

#[test]
fn the_adapter_is_the_connector_signer_and_verifier() {
    let adapter = OAuthStateKeyRingAdapter::new(ring());
    let verifier = adapter.clone();
    let claims = ConsentStateClaims {
        attempt_id: AuthorizationAttemptId {
            value: "attempt-connector".to_owned(),
        },
        nonce_id: StateNonceId {
            value: "nonce-connector".to_owned(),
        },
        audience: ConsentStateAudience {
            environment: "prod".to_owned(),
            callback_host: "console.example.com".to_owned(),
        },
        expires_at: Timestamp {
            seconds: NOW + 300,
            nanos: 0,
            ..Default::default()
        },
        signing_key_version: StateSigningKeyVersion { value: 1 },
    };

    let token = futures::executor::block_on(adapter.sign_state(claims.clone())).expect("sign");
    let verified = futures::executor::block_on(CallbackStateVerifier::verify(&verifier, &token))
        .expect("verify")
        .expect("valid");

    assert_eq!(verified.attempt_id, claims.attempt_id);
    assert_eq!(verified.state_nonce_id, claims.nonce_id);
    assert_eq!(verified.state_signing_version, claims.signing_key_version);

    adapter.revoke(1).expect("revoke");
    assert!(
        futures::executor::block_on(CallbackStateVerifier::verify(&verifier, &token))
            .expect("verify after revocation")
            .is_none()
    );
}
