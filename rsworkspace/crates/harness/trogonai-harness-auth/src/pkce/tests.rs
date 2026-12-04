use trogonai_harness_host::memory::FixedEntropy;

use super::{generate_pkce, pkce_challenge, random_url_safe_secret};

#[test]
fn a_url_safe_secret_is_forty_three_characters_from_thirty_two_bytes() {
    let secret = random_url_safe_secret(&FixedEntropy::zeroed());
    assert_eq!(secret.expose_text().len(), 43);
    assert_eq!(secret.expose_text(), "A".repeat(43));
}

#[test]
fn the_pkce_challenge_is_the_sha256_of_the_verifier_spelled_in_base64url() {
    let verifier = "A".repeat(43);
    let challenge = pkce_challenge(&verifier);
    assert_eq!(challenge.len(), 43);
    assert_ne!(challenge, verifier);
    assert_eq!(pkce_challenge(&verifier), challenge);
}

#[test]
fn generate_pkce_pairs_a_verifier_with_its_challenge() {
    let pair = generate_pkce(&FixedEntropy::zeroed());
    assert_eq!(pair.challenge, pkce_challenge(pair.verifier.expose_text()));
}
