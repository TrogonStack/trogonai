use super::*;
use crate::source::livekit::test_support::{
    TEST_API_KEY, TEST_NOW, body_hash, sign, sign_with, test_secret, valid_claims, valid_token,
};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use std::error::Error;

const BODY: &[u8] = br#"{"event":"room_started","id":"EV_abc"}"#;
const LEEWAY: Duration = Duration::from_secs(60);

fn api_key() -> LiveKitApiKey {
    LiveKitApiKey::new(TEST_API_KEY).unwrap()
}

fn api_secret() -> LiveKitApiSecret {
    LiveKitApiSecret::new(test_secret()).unwrap()
}

fn at(secs: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(secs)
}

fn check(token: &str, body: &[u8], now: u64) -> Result<(), SignatureError> {
    verify(token, &api_key(), &api_secret(), body, at(now), LEEWAY)
}

fn with(claims: Value, edit: impl FnOnce(&mut serde_json::Map<String, Value>)) -> Value {
    let mut claims = claims;
    edit(claims.as_object_mut().unwrap());
    claims
}

#[test]
fn error_display_messages() {
    assert_eq!(SignatureError::MissingBodyHash.to_string(), "token has no sha256 claim");
    assert_eq!(
        SignatureError::BodyHashMismatch.to_string(),
        "body hash does not match the sha256 claim"
    );
    assert_eq!(
        SignatureError::Expired(Duration::from_secs(5)).to_string(),
        "token expired 5s ago"
    );
    assert_eq!(
        SignatureError::NotYetValid(Duration::from_secs(5)).to_string(),
        "token is not valid for another 5s"
    );
    assert!(SignatureError::BodyHashMismatch.source().is_none());
}

#[test]
fn valid_token_verifies() {
    assert!(check(&valid_token(BODY), BODY, TEST_NOW).is_ok());
}

#[test]
fn token_signed_with_the_wrong_secret_is_rejected() {
    let token = sign_with(Algorithm::HS256, "some-other-secret-0123456789", &valid_claims(BODY));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn token_from_a_different_issuer_is_rejected() {
    let token = sign(&with(valid_claims(BODY), |c| {
        c.insert("iss".into(), json!("APIotherkey"));
    }));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn token_without_an_issuer_is_rejected() {
    let token = sign(&with(valid_claims(BODY), |c| {
        c.remove("iss");
    }));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn hs512_token_is_rejected() {
    let token = sign_with(Algorithm::HS512, &test_secret(), &valid_claims(BODY));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn alg_none_token_is_rejected() {
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"none","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(valid_claims(BODY).to_string());
    assert!(matches!(
        check(&format!("{header}.{payload}."), BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn eddsa_header_is_rejected() {
    let header = URL_SAFE_NO_PAD.encode(r#"{"alg":"EdDSA","typ":"JWT"}"#);
    let payload = URL_SAFE_NO_PAD.encode(valid_claims(BODY).to_string());
    let signature = URL_SAFE_NO_PAD.encode("not-a-real-signature");
    assert!(matches!(
        check(&format!("{header}.{payload}.{signature}"), BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn bearer_prefixed_token_is_rejected() {
    let token = format!("Bearer {}", valid_token(BODY));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn garbage_token_is_rejected() {
    assert!(matches!(
        check("not-a-jwt", BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn token_without_exp_is_rejected() {
    let token = sign(&with(valid_claims(BODY), |c| {
        c.remove("exp");
    }));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::InvalidToken(_))
    ));
}

#[test]
fn token_expired_within_leeway_is_accepted() {
    let token = valid_token(BODY);
    assert!(check(&token, BODY, TEST_NOW + 300 + 60).is_ok());
}

#[test]
fn token_expired_beyond_leeway_is_rejected() {
    let token = valid_token(BODY);
    assert!(matches!(
        check(&token, BODY, TEST_NOW + 300 + 61),
        Err(SignatureError::Expired(age)) if age == Duration::from_secs(61)
    ));
}

#[test]
fn token_not_yet_valid_within_leeway_is_accepted() {
    let token = valid_token(BODY);
    assert!(check(&token, BODY, TEST_NOW - 60).is_ok());
}

#[test]
fn token_with_nbf_in_the_future_beyond_leeway_is_rejected() {
    let token = valid_token(BODY);
    assert!(matches!(
        check(&token, BODY, TEST_NOW - 61),
        Err(SignatureError::NotYetValid(wait)) if wait == Duration::from_secs(61)
    ));
}

#[test]
fn exp_past_system_time_range_does_not_panic() {
    let token = sign(&with(valid_claims(BODY), |c| {
        c.insert("exp".to_owned(), json!(u64::MAX));
    }));
    assert!(check(&token, BODY, TEST_NOW).is_ok());
}

#[test]
fn nbf_past_system_time_range_is_rejected() {
    let token = sign(&with(valid_claims(BODY), |c| {
        c.insert("nbf".to_owned(), json!(u64::MAX));
    }));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::NotYetValid(_))
    ));
}

#[test]
fn token_without_nbf_is_accepted() {
    let token = sign(&with(valid_claims(BODY), |c| {
        c.remove("nbf");
    }));
    assert!(check(&token, BODY, TEST_NOW).is_ok());
}

#[test]
fn leeway_argument_is_honoured() {
    let token = valid_token(BODY);
    let now = at(TEST_NOW + 300 + 30);
    assert!(verify(&token, &api_key(), &api_secret(), BODY, now, Duration::from_secs(30)).is_ok());
    assert!(matches!(
        verify(&token, &api_key(), &api_secret(), BODY, now, Duration::from_secs(29)),
        Err(SignatureError::Expired(_))
    ));
}

#[test]
fn body_hash_mismatch_is_rejected() {
    let token = valid_token(BODY);
    assert!(matches!(
        check(&token, b"{\"event\":\"room_finished\"}", TEST_NOW),
        Err(SignatureError::BodyHashMismatch)
    ));
}

#[test]
fn missing_body_hash_is_rejected() {
    let token = sign(&with(valid_claims(BODY), |c| {
        c.remove("sha256");
    }));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::MissingBodyHash)
    ));
}

#[test]
fn unpadded_body_hash_is_rejected() {
    let token = sign(&with(valid_claims(BODY), |c| {
        c.insert("sha256".into(), json!(body_hash(BODY).trim_end_matches('=')));
    }));
    assert!(matches!(
        check(&token, BODY, TEST_NOW),
        Err(SignatureError::BodyHashMismatch)
    ));
}
