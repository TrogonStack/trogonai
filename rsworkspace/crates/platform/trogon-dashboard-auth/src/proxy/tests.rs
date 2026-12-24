use std::sync::LazyLock;

use http::HeaderValue;
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rand_core::OsRng;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::{Value, json};

use super::*;

const ISSUER: &str = "https://issuer.example/realms/dashboard";
const AUDIENCE: &str = "dashboard";
static KEY: LazyLock<RsaPrivateKey> = LazyLock::new(|| RsaPrivateKey::new(&mut OsRng, 2048).unwrap());

fn verifier() -> Arc<dyn OidcVerifier> {
    let jwks = json!({"keys": [{
        "kty": "RSA", "alg": "RS256", "kid": "test", "use": "sig",
        "n": URL_SAFE_NO_PAD.encode(KEY.n().to_bytes_be()),
        "e": URL_SAFE_NO_PAD.encode(KEY.e().to_bytes_be()),
    }]});
    Arc::new(JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(ISSUER).unwrap(),
        vec![AUDIENCE.into()],
        serde_json::from_value(jwks).unwrap(),
    ))
}

fn proxy_for(tenant: &str) -> TrustedProxy {
    let config =
        DashboardAuthentication::trusted_proxy("board", "edge", ISSUER, AUDIENCE, "https://board.example").unwrap();
    TrustedProxy::with_verifier(&config, tenant, verifier()).unwrap()
}

fn claims() -> Value {
    let now = UNIX_EPOCH.elapsed().unwrap().as_secs();
    json!({
        "iss": ISSUER, "aud": AUDIENCE, "sub": "viewer", "sid": "issuer-session",
        "preferred_username": "Viewer", "exp": now + 600, "iat": now, "jti": "first",
    })
}

fn signed(data: &Value) -> HeaderMap {
    let key = EncodingKey::from_rsa_der(KEY.to_pkcs1_der().unwrap().as_bytes());
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some("test".to_owned());
    let jwt = encode(&header, data, &key).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, format!("Bearer {jwt}").parse().unwrap());
    headers
}

#[tokio::test]
async fn requires_the_signed_issuer_audience_subject_and_live_expiry() {
    let proxy = proxy_for("tenant");
    let valid = claims();
    for required in ["iss", "aud", "sub", "exp"] {
        let mut data = valid.clone();
        data.as_object_mut().unwrap().remove(required);
        assert!(proxy.authenticate(&signed(&data)).await.is_err(), "missing {required}");
    }
    for (name, value) in [
        ("iss", json!("https://unrelated.example")),
        ("aud", json!("another-app")),
        ("aud", json!(["another-app", "other"])),
        ("aud", json!(null)),
        ("sub", json!(" ")),
        ("sid", json!("")),
        ("exp", json!(1)),
        ("iat", valid["exp"].clone()),
        ("nbf", valid["exp"].clone()),
    ] {
        let mut data = valid.clone();
        data[name] = value;
        assert!(proxy.authenticate(&signed(&data)).await.is_err(), "invalid {name}");
    }
}

#[tokio::test]
async fn rejects_ambiguous_or_unsigned_identity() {
    let proxy = proxy_for("tenant");
    let mut headers = HeaderMap::new();
    headers.insert("x-forwarded-user", HeaderValue::from_static("viewer"));
    headers.insert("cookie", HeaderValue::from_static("user=viewer"));
    assert!(proxy.authenticate(&headers).await.is_err());
    for bad in [
        "Basic a.b.c",
        "Bearer",
        "Bearer a.b",
        "Bearer a.b.c, Bearer a.b.c",
        "Bearer  a.b.c",
    ] {
        headers.insert(AUTHORIZATION, HeaderValue::from_static(bad));
        assert!(proxy.authenticate(&headers).await.is_err());
    }
    let mut valid = signed(&claims());
    valid.append(AUTHORIZATION, valid[AUTHORIZATION].clone());
    assert!(proxy.authenticate(&valid).await.is_err());
    let mut tampered = signed(&claims());
    let original = tampered[AUTHORIZATION].to_str().unwrap();
    let (input, _) = original.rsplit_once('.').unwrap();
    tampered.insert(AUTHORIZATION, format!("{input}.AA").parse().unwrap());
    assert!(proxy.authenticate(&tampered).await.is_err());
}

#[tokio::test]
async fn projects_only_public_session_fields_and_uses_the_verified_subject() {
    let proxy = proxy_for("tenant");
    let mut data = claims();
    data["aud"] = json!(["another-app", AUDIENCE]);
    let mut headers = signed(&data);
    headers.insert("x-forwarded-user", HeaderValue::from_static("untrusted"));
    let identity = proxy.authenticate(&headers).await.unwrap();
    assert!(identity.is_live());
    assert_eq!(identity.credential().claims().aud.as_str(), "tenant");
    assert_eq!(identity.credential().claims().sub.as_str(), "viewer");
    let tag = &identity.session().session_tag;
    assert!(!tag.is_empty());
    assert_ne!(tag, "issuer-session");
    assert_ne!(tag, &URL_SAFE_NO_PAD.encode(identity.binding()));
    assert_eq!(
        serde_json::to_value(identity.session()).unwrap(),
        json!({
            "external": true, "issuer": ISSUER, "subject": "viewer", "displayName": "Viewer",
            "expiresAtMs": data["exp"].as_u64().unwrap() * 1000, "sessionTag": tag,
        })
    );
}

#[tokio::test]
async fn rejects_stale_or_ambiguous_page_sessions() {
    let proxy = proxy_for("tenant");
    let identity = proxy.authenticate(&signed(&claims())).await.unwrap();
    let mut headers = HeaderMap::new();
    let name = "trogonai-session";
    assert!(identity.matches_session(&headers, name));
    headers.insert(name, HeaderValue::from_static("stale"));
    assert!(!identity.matches_session(&headers, name));
    let tag = HeaderValue::from_str(&identity.session().session_tag).unwrap();
    headers.insert(name, tag.clone());
    assert!(identity.matches_session(&headers, name));
    headers.append(name, tag);
    assert!(!identity.matches_session(&headers, name));
}

#[tokio::test]
async fn binds_consent_and_page_identity_to_one_issuer_session_and_tenant() {
    let proxy = proxy_for("tenant");
    let mut data = claims();
    let first = proxy.authenticate(&signed(&data)).await.unwrap();
    data["jti"] = json!("renewed");
    let refreshed = proxy.authenticate(&signed(&data)).await.unwrap();
    assert_eq!(first.binding(), refreshed.binding());
    assert_eq!(first.session().session_tag, refreshed.session().session_tag);
    let other_tenant = proxy_for("other").authenticate(&signed(&data)).await.unwrap();
    assert_ne!(first.binding(), other_tenant.binding());
    for field in ["sid", "sub"] {
        let mut other = data.clone();
        other[field] = json!("other");
        let switched = proxy.authenticate(&signed(&other)).await.unwrap();
        assert_ne!(first.binding(), switched.binding());
        assert_ne!(first.session().session_tag, switched.session().session_tag);
    }
    data.as_object_mut().unwrap().remove("sid");
    let unbound = proxy.authenticate(&signed(&data)).await.unwrap();
    data["jti"] = json!("another-token");
    let next = proxy.authenticate(&signed(&data)).await.unwrap();
    assert_ne!(unbound.binding(), next.binding());
}

#[test]
fn refuses_a_gateway_session_for_proxy_authentication() {
    let mut config =
        DashboardAuthentication::trusted_proxy("board", "edge", ISSUER, AUDIENCE, "https://board.example").unwrap();
    config.spec.session.mode = crate::SessionMode::Gateway(crate::GatewaySessionSpec {
        max_age_seconds: 3600,
        idle_timeout_seconds: 3600,
    });
    assert!(TrustedProxy::with_verifier(&config, "tenant", verifier()).is_err());
}
