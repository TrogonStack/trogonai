use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use trogon_aauth_verify::jwk_thumbprint;

use super::*;

#[test]
fn relay_signer_has_the_ready_confirmation_thumbprint_for_one_attempt() {
    let (attempt, relay) = AttemptConfirmationKey::generate_with_relay_key().unwrap();
    let ready = serde_json::json!({
        "kty": "OKP", "crv": "Ed25519", "x": URL_SAFE_NO_PAD.encode(attempt.public_key().as_bytes())
    });
    assert_eq!(&ready, relay.public_jwk());
    assert_eq!(jwk_thumbprint(&ready).unwrap(), relay.key_id());
    let (other_attempt, other_relay) = AttemptConfirmationKey::generate_with_relay_key().unwrap();
    assert_ne!(other_attempt.public_key(), attempt.public_key());
    assert_ne!(other_relay.key_id(), relay.key_id());
}
