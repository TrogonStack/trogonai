use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use ed25519_dalek::VerifyingKey;
use sha2::{Digest, Sha256};

const PEM_BEGIN: &str = "-----BEGIN PUBLIC KEY-----";
const PEM_END: &str = "-----END PUBLIC KEY-----";

/// DER prefix of an Ed25519 `SubjectPublicKeyInfo`, followed by the 32 key bytes.
const SPKI_PREFIX: [u8; 12] = [0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00];

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnrouteHookKeyError {
    #[error("public key must not be empty")]
    Empty,
    #[error("public key is not valid base64")]
    NotBase64,
    #[error("public key is not a raw 32 byte Ed25519 key or an Ed25519 SubjectPublicKeyInfo")]
    NotEd25519,
}

/// An Enroute hook signing public key.
///
/// Accepts a PEM `PUBLIC KEY` block, the base64 of its DER, or the base64 of the raw 32 byte key.
/// `key_id` is the RFC 7638 JWK thumbprint, which is what Enroute puts in `keyid`, so the key a
/// request names is found without configuring identifiers by hand. A public key is not a secret,
/// so it is shown in `Debug`.
#[derive(Clone)]
pub struct EnrouteHookKey {
    key: VerifyingKey,
    key_id: String,
}

impl EnrouteHookKey {
    pub fn new(value: impl AsRef<str>) -> Result<Self, EnrouteHookKeyError> {
        let value = value.as_ref().trim();
        if value.is_empty() {
            return Err(EnrouteHookKeyError::Empty);
        }
        let body: String = if value.starts_with(PEM_BEGIN) {
            value
                .strip_prefix(PEM_BEGIN)
                .and_then(|rest| rest.trim_end().strip_suffix(PEM_END))
                .ok_or(EnrouteHookKeyError::NotEd25519)?
                .split_whitespace()
                .collect()
        } else {
            value.split_whitespace().collect()
        };
        let der = STANDARD.decode(body).map_err(|_| EnrouteHookKeyError::NotBase64)?;
        let raw: [u8; 32] = match der.strip_prefix(&SPKI_PREFIX) {
            Some(raw) => raw.try_into().map_err(|_| EnrouteHookKeyError::NotEd25519)?,
            None => der.as_slice().try_into().map_err(|_| EnrouteHookKeyError::NotEd25519)?,
        };
        let key = VerifyingKey::from_bytes(&raw).map_err(|_| EnrouteHookKeyError::NotEd25519)?;
        let thumbprint_input = format!(
            r#"{{"crv":"Ed25519","kty":"OKP","x":"{}"}}"#,
            URL_SAFE_NO_PAD.encode(raw)
        );
        let key_id = URL_SAFE_NO_PAD.encode(Sha256::digest(thumbprint_input.as_bytes()));
        Ok(Self { key, key_id })
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    pub(crate) fn verifying_key(&self) -> &VerifyingKey {
        &self.key
    }
}

impl fmt::Debug for EnrouteHookKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "EnrouteHookKey({})", self.key_id)
    }
}

#[cfg(test)]
mod tests;
