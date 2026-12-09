use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const TEST_NOW: u64 = 1_700_000_000;
pub const TEST_API_KEY: &str = "APItestkey";

pub fn test_secret() -> String {
    ["livekit-", "api-", "secret-", "for-tests-0123456789"].concat()
}

pub fn body_hash(body: &[u8]) -> String {
    STANDARD.encode(Sha256::digest(body))
}

/// Claims shaped like the ones LiveKit signs for a webhook: issuer, a five minute
/// validity window around `TEST_NOW`, and the body hash.
pub fn valid_claims(body: &[u8]) -> Value {
    json!({
        "iss": TEST_API_KEY,
        "nbf": TEST_NOW,
        "exp": TEST_NOW + 300,
        "sha256": body_hash(body),
    })
}

pub fn sign_with(algorithm: Algorithm, secret: &str, claims: &Value) -> String {
    encode(
        &Header::new(algorithm),
        claims,
        &EncodingKey::from_secret(secret.as_bytes()),
    )
    .unwrap()
}

pub fn sign(claims: &Value) -> String {
    sign_with(Algorithm::HS256, &test_secret(), claims)
}

pub fn valid_token(body: &[u8]) -> String {
    sign(&valid_claims(body))
}
