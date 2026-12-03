use std::collections::HashSet;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use super::{LiveKitApiKey, LiveKitApiSecret};

#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum SignatureError {
    #[error("token, signature, issuer or required claims invalid")]
    InvalidToken(#[source] jsonwebtoken::errors::Error),
    #[error("token expired {0:?} ago")]
    Expired(Duration),
    #[error("token is not valid for another {0:?}")]
    NotYetValid(Duration),
    #[error("token has no sha256 claim")]
    MissingBodyHash,
    #[error("body hash does not match the sha256 claim")]
    BodyHashMismatch,
}

#[derive(Deserialize)]
struct Claims {
    exp: u64,
    nbf: Option<u64>,
    sha256: Option<String>,
}

/// Verifies a LiveKit webhook `Authorization` token against the raw request body.
///
/// LiveKit sends the bare JWT in `Authorization`, without a `Bearer` prefix, so a
/// prefixed value fails as a malformed token. The token must be HS256 signed with
/// the API secret, carry the API key as `iss`, and carry an `exp`. `exp` and `nbf`
/// are checked against `now` with `leeway`, which matches LiveKit's own verifier.
/// The `sha256` claim must equal the standard base64 SHA-256 of `body`, compared
/// in constant time.
pub fn verify(
    token: &str,
    api_key: &LiveKitApiKey,
    api_secret: &LiveKitApiSecret,
    body: &[u8],
    now: SystemTime,
    leeway: Duration,
) -> Result<(), SignatureError> {
    let mut validation = Validation::new(Algorithm::HS256);
    validation.algorithms = vec![Algorithm::HS256];
    validation.validate_exp = false;
    validation.validate_nbf = false;
    validation.validate_aud = false;
    validation.required_spec_claims = HashSet::from(["exp".to_owned(), "iss".to_owned()]);
    validation.set_issuer(&[api_key.as_str()]);

    let key = DecodingKey::from_secret(api_secret.as_str().as_bytes());
    let claims = decode::<Claims>(token, &key, &validation)
        .map_err(SignatureError::InvalidToken)?
        .claims;

    // A claim past what `SystemTime` can hold is treated as never expiring or
    // never valid, rather than panicking on overflow.
    if let Some(expires_at) = UNIX_EPOCH.checked_add(Duration::from_secs(claims.exp))
        && let Ok(overdue) = now.duration_since(expires_at)
        && overdue > leeway
    {
        return Err(SignatureError::Expired(overdue));
    }

    if let Some(nbf) = claims.nbf {
        let Some(valid_from) = UNIX_EPOCH.checked_add(Duration::from_secs(nbf)) else {
            return Err(SignatureError::NotYetValid(Duration::MAX));
        };
        if let Ok(early) = valid_from.duration_since(now)
            && early > leeway
        {
            return Err(SignatureError::NotYetValid(early));
        }
    }

    let claimed = claims.sha256.ok_or(SignatureError::MissingBodyHash)?;
    let expected = STANDARD.encode(Sha256::digest(body));
    if !bool::from(expected.as_bytes().ct_eq(claimed.as_bytes())) {
        return Err(SignatureError::BodyHashMismatch);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
