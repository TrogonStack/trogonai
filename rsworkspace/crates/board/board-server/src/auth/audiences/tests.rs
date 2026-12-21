use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use a2a_auth_callout::{
    AudienceAccount,
    credentials::oidc::{BearerToken, JwksOidcVerifier, OidcIssuerUrl, OidcVerifier},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode, jwk::JwkSet};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, rand_core::OsRng, traits::PublicKeyParts};
use serde_json::{Value, json};

use super::{AuthorizedParties, accepted_audiences};

#[test]
fn the_primary_audience_alone_is_the_existing_single_audience_config() {
    assert_eq!(accepted_audiences("board", None).unwrap(), ["board"]);
    assert_eq!(accepted_audiences("board", Some("")).unwrap(), ["board"]);
    assert_eq!(accepted_audiences("board", Some(" , ")).unwrap(), ["board"]);
}

#[test]
fn additional_audiences_follow_the_primary_without_blanks_or_repeats() {
    assert_eq!(
        accepted_audiences("board", Some(" console , ,board,console,cli ")).unwrap(),
        ["board", "console", "cli"]
    );
}

#[test]
fn a_blank_primary_audience_is_refused() {
    assert!(accepted_audiences(" ", Some("console")).is_err());
}

// ---------------------------------------------------------------- authorized parties

const ISSUER: &str = "https://issuer.example.invalid";
const TENANT: &str = "board-tenant";
const BOARD: &str = "board";
const CONSOLE: &str = "console";
const OTHER: &str = "other-client";

struct Keys {
    encoding: EncodingKey,
    jwks: JwkSet,
}

fn keys() -> Keys {
    let private = RsaPrivateKey::new(&mut OsRng, 2048).unwrap();
    let public = private.to_public_key();
    let jwks = serde_json::from_value(json!({"keys":[{
        "kty":"RSA","alg":"RS256","kid":"audiences","use":"sig","key_ops":["verify"],
        "n":URL_SAFE_NO_PAD.encode(public.n().to_bytes_be()),"e":URL_SAFE_NO_PAD.encode(public.e().to_bytes_be())
    }]}))
    .unwrap();
    Keys {
        encoding: EncodingKey::from_rsa_der(private.to_pkcs1_der().unwrap().as_bytes()),
        jwks,
    }
}

fn mint(keys: &Keys, claims: Value) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("audiences".into());
    let mut claims = claims.as_object().unwrap().clone();
    claims.insert("iss".into(), json!(ISSUER));
    claims.insert("sub".into(), json!("person-1"));
    claims.insert("iat".into(), json!(now));
    claims.insert("exp".into(), json!(now + 300));
    encode(&header, &claims, &keys.encoding).unwrap()
}

/// Board's verifier, accepting its own audience and the Console's.
fn verifier(keys: &Keys) -> AuthorizedParties {
    let audiences = accepted_audiences(BOARD, Some(CONSOLE)).unwrap();
    let inner = JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(ISSUER).unwrap(),
        audiences.clone(),
        keys.jwks.clone(),
    );
    AuthorizedParties::new(Arc::new(inner), &audiences).unwrap()
}

async fn accepts(keys: &Keys, claims: Value) -> bool {
    let token = mint(keys, claims);
    verifier(keys)
        .verify(&BearerToken::new(token), &AudienceAccount::try_new(TENANT).unwrap())
        .await
        .is_ok()
}

#[tokio::test]
async fn a_token_for_the_primary_audience_needs_no_authorized_party() {
    let keys = keys();
    assert!(accepts(&keys, json!({"aud": BOARD})).await);
    assert!(accepts(&keys, json!({"aud": [BOARD, OTHER], "azp": OTHER})).await);
    assert!(accepts(&keys, json!({"aud": [BOARD, CONSOLE], "azp": OTHER})).await);
}

#[tokio::test]
async fn a_token_for_an_additional_audience_is_accepted_when_issued_to_that_audience() {
    let keys = keys();
    assert!(accepts(&keys, json!({"aud": CONSOLE, "azp": CONSOLE})).await);
    assert!(accepts(&keys, json!({"aud": [CONSOLE, OTHER], "azp": CONSOLE})).await);
}

#[tokio::test]
async fn a_token_for_an_additional_audience_is_refused_unless_issued_to_that_audience() {
    let keys = keys();
    assert!(!accepts(&keys, json!({"aud": CONSOLE})).await);
    assert!(!accepts(&keys, json!({"aud": CONSOLE, "azp": OTHER})).await);
    assert!(!accepts(&keys, json!({"aud": [CONSOLE, OTHER], "azp": OTHER})).await);
    assert!(!accepts(&keys, json!({"aud": CONSOLE, "azp": [CONSOLE]})).await);
}

#[tokio::test]
async fn the_inner_verifier_still_decides_first() {
    let keys = keys();
    assert!(!accepts(&keys, json!({"aud": OTHER, "azp": OTHER})).await);
    assert!(!accepts(&keys, json!({"aud": OTHER, "azp": CONSOLE})).await);
}

#[test]
fn an_empty_audience_list_is_refused() {
    let keys = keys();
    let inner = JwksOidcVerifier::with_static_jwks(OidcIssuerUrl::parse(ISSUER).unwrap(), vec![], keys.jwks);
    assert!(AuthorizedParties::new(Arc::new(inner), &[]).is_err());
}
