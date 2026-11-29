//! PKCE secret generation for browser OAuth sign-in.

use sha2::{Digest, Sha256};
use trogonai_harness_host::Entropy;
use trogonai_harness_text::base64::encode_url_safe_no_pad;

use crate::secret::SecretBytes;

mod constants;
use constants::SECRET_ENTROPY_BYTES;

/// A PKCE verifier and the S256 challenge derived from it.
#[derive(Debug, PartialEq, Eq)]
pub struct PkcePair {
    /// The secret proven at the token endpoint.
    pub verifier: SecretBytes,
    /// The digest sent to the authorization endpoint.
    pub challenge: String,
}

/// Draws a URL-safe secret from secure entropy.
#[must_use]
pub fn random_url_safe_secret(entropy: &dyn Entropy) -> SecretBytes {
    let mut bytes = [0u8; SECRET_ENTROPY_BYTES];
    entropy.fill(&mut bytes);
    SecretBytes::from_text(&encode_url_safe_no_pad(&bytes))
}

/// Derives the S256 PKCE challenge from one verifier.
#[must_use]
pub fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    encode_url_safe_no_pad(&digest)
}

/// Draws a verifier and derives its challenge.
#[must_use]
pub fn generate_pkce(entropy: &dyn Entropy) -> PkcePair {
    let verifier = random_url_safe_secret(entropy);
    let challenge = pkce_challenge(verifier.expose_text());
    PkcePair { verifier, challenge }
}

#[cfg(test)]
mod tests;
