use super::*;
use serde_json::json;

const CLIENT: &str = "console";

#[test]
fn a_login_is_admitted_only_from_a_current_id_token() {
    let now = 1_000;
    let admits = |issued_at: u64, expires_at: u64| {
        let claims: IdTokenClaims = serde_json::from_value(json!({
            "iss": "https://login.example",
            "aud": CLIENT,
            "sub": "person.example",
            "nonce": "browser-nonce",
            "iat": issued_at,
            "exp": expires_at
        }))
        .unwrap();
        login_deadline(&claims, UNIX_EPOCH + Duration::from_secs(now)).is_ok()
    };
    assert!(admits(now, now + 600));
    assert!(admits(now - 300, now + 600));
    assert!(!admits(now - 301, now + 600));
    assert!(!admits(now + 1, now + 600));
    assert!(!admits(now, now));
    assert!(!admits(now, u64::MAX));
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
