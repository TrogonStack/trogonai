use super::*;
use serde_json::json;

const CLIENT: &str = "console";

#[test]
fn claim_and_email_requirements_work_independently() {
    let mut claims: IdTokenClaims = serde_json::from_value(json!({
        "iss": "https://login.example", "sub": "member", "aud": CLIENT, "iat": 1000, "exp": 1600,
    }))
    .unwrap();
    let claim_only = SignInRequirements {
        required_claim: Some("https://identity.example/groups=Console users".parse().unwrap()),
        require_verified_email: false,
    };
    let email_only = SignInRequirements {
        required_claim: None,
        require_verified_email: true,
    };
    assert!(SignInRequirements::default().allows(&claims));
    assert!(!claim_only.allows(&claims));
    assert!(!email_only.allows(&claims));
    claims
        .extra
        .insert("https://identity.example/groups".into(), json!(["Console users"]));
    assert!(claim_only.allows(&claims));
    assert!(!email_only.allows(&claims));
    claims.extra.clear();
    claims.extra.insert("email".into(), json!("person@example"));
    claims.extra.insert("email_verified".into(), json!(true));
    assert!(email_only.allows(&claims));
    assert!(!claim_only.allows(&claims));
}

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
    let origin = "https://console.example";
    let config = direct_oidc_config("https://login.example/realms/team", "tenant-console", origin).unwrap();
    let authentication = Oidc::authentication_contract(&config, origin).unwrap();
    let json = serde_json::to_value(authentication.public_view()).unwrap();
    assert_eq!(json["kind"], "DashboardAuthentication");
    assert_eq!(json["spec"]["publicOrigin"], "https://console.example");
    assert_eq!(json["spec"]["session"]["kind"], "gateway");
    assert_eq!(json["spec"]["methods"][0]["kind"], "oidc");
    let spec = &json["spec"]["methods"][0]["spec"];
    assert_eq!(spec["issuer"], "https://login.example/realms/team");
    assert_eq!(spec["clientId"], "tenant-console");
    assert_eq!(spec["callbackPath"], "/auth/callback");
    assert_eq!(spec["scopes"], json!(["openid"]));
    assert!(spec.get("clientSecretRef").is_none());
}

#[test]
fn console_rejects_incompatible_direct_oidc_settings_before_discovery() {
    let origin = "https://console.example";
    let callback = "https://console.example/auth/callback";
    for (redirect, secret_file, scopes) in [
        ("https://other.example/auth/callback", None, vec!["openid"]),
        ("https://console.example/other", None, vec!["openid"]),
        ("https://console.example/auth/callback?rd=/", None, vec!["openid"]),
        (callback, Some("/client-secret".to_owned()), vec!["openid"]),
        (callback, None, vec!["openid", "profile"]),
    ] {
        let config = DirectOidcConfig::try_new("https://login.example", CLIENT, redirect, secret_file, scopes).unwrap();
        assert!(matches!(
            Oidc::authentication_contract(&config, origin),
            Err(OidcError::Configuration)
        ));
    }
}
