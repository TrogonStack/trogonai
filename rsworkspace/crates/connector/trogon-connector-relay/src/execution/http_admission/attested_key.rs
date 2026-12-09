use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Serialize;
use serde_json::Value;
use trogon_aauth_verify::jwk_thumbprint;
use trogonai_proto::connections::types::v1alpha1::Digest;

#[derive(Serialize)]
struct PublicJwk {
    crv: &'static str,
    kty: &'static str,
    x: String,
}

/// The service-attested Ed25519 confirmation key for one live grant.
///
/// The key is never read from the request. The caller obtains it from
/// service state and proves it is the key named by the grant's
/// `confirmation_key_thumbprint` before admission can use it.
#[derive(Clone, Debug)]
pub struct AttestedConfirmationKey {
    verifying_key: VerifyingKey,
    key_id: String,
}

impl AttestedConfirmationKey {
    /// Builds an attested key from raw Ed25519 public-key bytes.
    pub fn from_ed25519_public_key(bytes: [u8; 32]) -> Result<Self, AttestedKeyError> {
        let verifying_key = VerifyingKey::from_bytes(&bytes).map_err(|_| AttestedKeyError::InvalidPublicKey)?;
        let jwk = serde_json::to_value(PublicJwk {
            crv: "Ed25519",
            kty: "OKP",
            x: URL_SAFE_NO_PAD.encode(bytes),
        })
        .map_err(|_| AttestedKeyError::InvalidJwk)?;
        let key_id = jwk_thumbprint(&jwk).map_err(|_| AttestedKeyError::InvalidJwk)?;
        Ok(Self { verifying_key, key_id })
    }

    /// Builds an attested key from a public OKP JWK held in service state.
    pub fn from_public_jwk(jwk: &Value) -> Result<Self, AttestedKeyError> {
        if jwk.get("d").is_some()
            || jwk.get("kty").and_then(Value::as_str) != Some("OKP")
            || jwk.get("crv").and_then(Value::as_str) != Some("Ed25519")
        {
            return Err(AttestedKeyError::InvalidJwk);
        }
        let encoded = jwk
            .get("x")
            .and_then(Value::as_str)
            .ok_or(AttestedKeyError::InvalidJwk)?;
        let bytes = URL_SAFE_NO_PAD
            .decode(encoded)
            .map_err(|_| AttestedKeyError::InvalidJwk)?;
        let bytes: [u8; 32] = bytes.try_into().map_err(|_| AttestedKeyError::InvalidJwk)?;
        if URL_SAFE_NO_PAD.encode(bytes) != encoded {
            return Err(AttestedKeyError::InvalidJwk);
        }
        let mut key = Self::from_ed25519_public_key(bytes)?;
        key.key_id = jwk_thumbprint(jwk).map_err(|_| AttestedKeyError::InvalidJwk)?;
        Ok(key)
    }

    /// The unpadded base64url RFC 7638 SHA-256 public OKP JWK thumbprint.
    #[must_use]
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// Requires this key to be the one named by the live grant.
    pub fn require_grant_thumbprint(&self, thumbprint: &Digest) -> Result<(), AttestedKeyError> {
        if thumbprint.algorithm != "sha256" || thumbprint.value.len() != 32 {
            return Err(AttestedKeyError::InvalidGrantThumbprint);
        }
        let raw = URL_SAFE_NO_PAD
            .decode(&self.key_id)
            .map_err(|_| AttestedKeyError::InvalidJwk)?;
        if raw != thumbprint.value {
            return Err(AttestedKeyError::ThumbprintMismatch);
        }
        Ok(())
    }

    pub(crate) fn verify(&self, message: &[u8], signature: &Signature) -> bool {
        self.verifying_key.verify_strict(message, signature).is_ok()
    }
}

#[derive(Clone, Debug, Eq, PartialEq, thiserror::Error)]
pub enum AttestedKeyError {
    #[error("attested key is not a public Ed25519 OKP JWK")]
    InvalidJwk,
    #[error("attested key bytes are not an Ed25519 public key")]
    InvalidPublicKey,
    #[error("grant confirmation key thumbprint is invalid")]
    InvalidGrantThumbprint,
    #[error("attested key does not match the grant confirmation key thumbprint")]
    ThumbprintMismatch,
}
