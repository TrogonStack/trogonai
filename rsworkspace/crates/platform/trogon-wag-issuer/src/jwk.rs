use aws_lc_rs::signature::{ECDSA_P256_SHA256_FIXED, ParsedPublicKey};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Serialize;
use sha2::{Digest, Sha256};
use trogon_key_management::{JwsAlgorithm, VerificationKey};

use crate::constants::P256_SPKI_PREFIX;

/// A published signing key. `kid` is the key's RFC 7638 thumbprint, so it
/// names the key itself rather than a provider version number.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub(crate) struct Jwk {
    kty: &'static str,
    crv: &'static str,
    x: String,
    y: String,
    pub(crate) kid: String,
    alg: &'static str,
    #[serde(rename = "use")]
    use_: &'static str,
}

/// A provider key version checked to be a real P-256 point, as published and
/// as used to verify what custody signed with it.
pub(crate) struct PublishedKey {
    pub(crate) jwk: Jwk,
    verifier: ParsedPublicKey,
}

impl PublishedKey {
    pub(crate) fn new(key: &VerificationKey) -> Result<Self, JwkError> {
        match key.algorithm() {
            JwsAlgorithm::Es256 => {
                let verifier = ParsedPublicKey::new(&ECDSA_P256_SHA256_FIXED, key.spki_der()).map_err(|_| JwkError)?;
                let point = key.spki_der().strip_prefix(&P256_SPKI_PREFIX).ok_or(JwkError)?;
                let (tag, coordinates) = point.split_first().ok_or(JwkError)?;
                if *tag != 0x04 || coordinates.len() != 64 {
                    return Err(JwkError);
                }
                let (x, y) = coordinates.split_at(32);
                let x = URL_SAFE_NO_PAD.encode(x);
                let y = URL_SAFE_NO_PAD.encode(y);
                // RFC 7638: the required members only, in lexicographic
                // order; every value is base64url, so nothing needs escaping.
                let canonical = format!(r#"{{"crv":"P-256","kty":"EC","x":"{x}","y":"{y}"}}"#);
                Ok(Self {
                    jwk: Jwk {
                        kty: "EC",
                        crv: "P-256",
                        kid: URL_SAFE_NO_PAD.encode(Sha256::digest(canonical.as_bytes())),
                        x,
                        y,
                        alg: JwsAlgorithm::Es256.name(),
                        use_: "sig",
                    },
                    verifier,
                })
            }
        }
    }

    pub(crate) fn verifies(&self, input: &[u8], signature: &[u8]) -> bool {
        self.verifier.verify_sig(input, signature).is_ok()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("the provider published a key that is not a valid P-256 SubjectPublicKeyInfo")]
pub struct JwkError;
