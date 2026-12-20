use super::*;
use serde_json::{Value, json};

const CLIENT: &str = "console";

fn claims(issuer: &str, now: u64) -> Value {
    json!({
        "iss": issuer,
        "aud": CLIENT,
        "sub": "person.example",
        "nonce": "browser-nonce",
        "iat": now,
        "exp": now + 600
    })
}

#[test]
fn signed_claims_must_bind_the_login_to_the_expected_client_and_time_window() {
    let issuer = "https://login.example";
    let now = 1_000;
    let issued_at = UNIX_EPOCH + Duration::from_secs(now);
    let admits = |value: Value| {
        serde_json::from_value::<LoginClaims>(value)
            .is_ok_and(|claims| claims.deadline(issuer, CLIENT, "browser-nonce", issued_at).is_ok())
    };
    let valid = claims(issuer, now);
    assert!(admits(valid.clone()));
    let mut multi = valid.clone();
    multi["aud"] = json!([CLIENT, "other"]);
    assert!(!admits(multi.clone()));
    multi["azp"] = json!(CLIENT);
    assert!(admits(multi.clone()));
    multi["azp"] = json!("other");
    assert!(!admits(multi));
    for (field, value) in [
        ("iss", json!("https://different.example")),
        ("nonce", json!("another-login")),
        ("aud", json!("other")),
        ("aud", json!([])),
        ("azp", json!("other")),
        ("azp", Value::Null),
        ("iat", json!(now + 1)),
        ("iat", json!(now - 301)),
        ("iat", json!(1.5)),
        ("exp", json!(now)),
        ("exp", json!(u64::MAX)),
    ] {
        let mut invalid = valid.clone();
        invalid[field] = value;
        assert!(!admits(invalid), "{field}");
    }
    for field in ["iss", "aud", "sub", "nonce", "exp", "iat"] {
        let mut invalid = valid.clone();
        invalid.as_object_mut().unwrap().remove(field);
        assert!(!admits(invalid), "{field}");
    }
}

#[test]
fn oidc_urls_reject_credentials_queries_fragments_and_ambiguous_authorities() {
    for url in [
        "http://login.example",
        "https://person@localhost",
        "https://@login.example",
        "https:///login.example",
        "https://login.example/authorize?client_id=other",
        "https://login.example/#fragment",
        "https://login.example/with space",
        "https://login.example\\path",
    ] {
        assert!(https_url(url).is_none());
    }
}

#[test]
fn console_oidc_configuration_projects_to_the_shared_dashboard_contract() {
    let authentication =
        Oidc::authentication_contract("https://login.example", CLIENT, "https://console.example").unwrap();
    let json = serde_json::to_value(authentication).unwrap();
    assert_eq!(json["kind"], "DashboardAuthentication");
    assert_eq!(json["spec"]["publicOrigin"], "https://console.example");
    assert_eq!(json["spec"]["session"]["kind"], "gateway");
    assert_eq!(json["spec"]["methods"][0]["kind"], "oidc");
    assert!(json["spec"]["methods"][0]["spec"].get("clientSecretRef").is_none());
    assert_eq!(json["spec"]["methods"][0]["spec"]["scopes"], json!(["openid"]));
}
