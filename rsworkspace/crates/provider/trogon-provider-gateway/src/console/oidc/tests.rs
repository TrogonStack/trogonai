use std::net::Ipv4Addr;
use std::sync::{Arc, LazyLock};

use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use nkeys::KeyPair;
use rsa::pkcs1::EncodeRsaPrivateKey;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::TcpListener;

use a2a_auth_callout::credentials::oidc::OidcIssuerUrl;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{StatusCode, header};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use trogon_identity_types::{PrincipalKind, SubjectPrincipal};
use trogon_oidc::{ClaimMatcher, ClaimPolicy, WellKnownClaim};
use trogon_provider_gateway::console_identity::{
    ConsoleIdentity, OidcError, direct_oidc_config, direct_oidc_config_with_policy,
};
use trogon_secrets_client::TenantAccount;
use url::Url;

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "share the TLS issuer with the local Console acceptance tests"
    )
)]
#[path = "tests/issuer.rs"]
mod issuer;
use issuer::{CLIENT, CONSOLE, Issuer, claims, cookie_headers, sign, signed_login, signing_keys};

fn tenant() -> TenantAccount {
    TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap()
}

impl Issuer {
    async fn discover(&self, doc: Value, tenant: &TenantAccount) -> Result<ConsoleIdentity, OidcError> {
        let (result, _) = tokio::join!(
            ConsoleIdentity::discover_for_tenant(&self.issuer, CLIENT, CONSOLE, tenant, Some(self.ca.as_bytes())),
            self.respond("GET /oidc/.well-known/openid-configuration", "200 OK", doc),
        );
        result
    }
}

#[tokio::test]
async fn invalid_local_settings_are_rejected_before_discovery() {
    trogon_std::tls::install_default_crypto_provider();
    let account = tenant();
    assert!(matches!(
        ConsoleIdentity::discover(
            "https://login.example",
            CLIENT,
            CONSOLE,
            &account,
            "owner",
            Some(b"invalid")
        )
        .await,
        Err(OidcError::Configuration)
    ));
    for owner in ["", " ", " foo", "abc\n"] {
        assert!(matches!(
            ConsoleIdentity::discover("https://login.example", CLIENT, CONSOLE, &account, owner, None).await,
            Err(OidcError::Configuration)
        ));
    }
    for (issuer, client, origin) in [
        ("http://login.example", CLIENT, CONSOLE),
        ("https://login.example", "", CONSOLE),
        ("https://login.example", CLIENT, "http://console.example"),
        ("https://login.example", CLIENT, "https://console.example/other"),
    ] {
        assert!(matches!(
            ConsoleIdentity::discover_for_tenant(issuer, client, origin, &account, None).await,
            Err(OidcError::Configuration)
        ));
    }
}

#[tokio::test]
async fn discovery_pins_the_issuer_and_rejects_cross_origin_endpoints_or_plain_pkce() {
    let service = Issuer::new().await;
    let tenant = tenant();
    for field in ["issuer", "authorization_endpoint", "token_endpoint", "jwks_uri"] {
        let mut doc = service.metadata();
        doc[field] = json!("https://other.example/oidc");
        assert!(matches!(
            service.discover(doc, &tenant).await,
            Err(OidcError::Discovery)
        ));
    }
    for field in ["authorization_endpoint", "token_endpoint", "jwks_uri"] {
        for invalid in [
            format!("{}/endpoint?tenant=other", service.issuer),
            format!("{}/endpoint#fragment", service.issuer),
            service.issuer.replace("https://", "https://person@"),
        ] {
            let mut doc = service.metadata();
            doc[field] = json!(invalid);
            assert!(
                matches!(service.discover(doc, &tenant).await, Err(OidcError::Discovery)),
                "{field}: {invalid}"
            );
        }
    }
    for methods in [json!(["plain"]), json!([])] {
        let mut doc = service.metadata();
        doc["code_challenge_methods_supported"] = methods;
        assert!(matches!(
            service.discover(doc, &tenant).await,
            Err(OidcError::Discovery)
        ));
    }
    let (result, _) = tokio::join!(
        ConsoleIdentity::discover_for_tenant(&service.issuer, CLIENT, CONSOLE, &tenant, Some(service.ca.as_bytes())),
        service.respond(
            "GET /oidc/.well-known/openid-configuration",
            "302 Found\r\nLocation: /other",
            service.metadata()
        ),
    );
    assert!(matches!(result, Err(OidcError::Request)));
}

enum Proof {
    Signed,
    WrongNonce,
    Tampered,
}

async fn complete(
    issuer: &Issuer,
    console: &ConsoleIdentity,
    subject: &str,
    proof: Proof,
    prompt: Option<&str>,
) -> Result<axum::http::HeaderValue, OidcError> {
    issuer::exchange(console, issuer, prompt, "openid", |nonce| {
        let nonce = if matches!(proof, Proof::WrongNonce) {
            "another-login"
        } else {
            nonce
        };
        let (mut token, jwks, now) = signed_login(issuer, nonce, subject);
        if matches!(proof, Proof::Tampered) {
            token.push('x');
        }
        (token, jwks, now)
    })
    .await
}

#[tokio::test]
async fn public_client_exchanges_the_code_for_a_verified_tenant_scoped_person_and_deadline() {
    let service = Issuer::new().await;
    let tenant = tenant();
    let console = service.discover(service.metadata(), &tenant).await.unwrap();
    let (_, url) = console.begin(&axum::http::HeaderMap::new()).unwrap();
    let params: std::collections::BTreeMap<_, _> = url.query_pairs().collect();
    assert_eq!(params["redirect_uri"], "https://console.example/auth/callback");
    let active = complete(
        &service,
        &console,
        "person.example",
        Proof::Signed,
        Some("select_account"),
    )
    .await
    .unwrap();
    let headers = cookie_headers(&active);
    let person = console.authenticate(&headers).unwrap();
    assert!(console.credential(&headers).is_some());
    assert_eq!(person.kind(), PrincipalKind::Person);
    assert_eq!(person.id().as_str().len(), 32);
    assert!(format!("_INBOX.{tenant}.{person}").len() <= 128);
    let ttl = console.remaining(&headers).unwrap();
    assert!(ttl > Duration::from_secs(570) && ttl <= Duration::from_secs(600));
    for proof in [Proof::WrongNonce, Proof::Tampered] {
        assert!(matches!(
            complete(&service, &console, "person.example", proof, Some("select_account")).await,
            Err(OidcError::Rejected)
        ));
    }
}

#[tokio::test]
async fn oidc_sign_in_enforces_only_the_configured_id_token_requirements() {
    let service = Issuer::new().await;
    let tenant = tenant();
    let console_member = ClaimMatcher::new(WellKnownClaim::Groups, "console-member");
    let claim_policy = ClaimPolicy::default()
        .require(console_member)
        .require(ClaimMatcher::new(WellKnownClaim::Amr, "pwd"))
        .require(ClaimMatcher::new(WellKnownClaim::Amr, "otp"))
        .require_verified_email();
    let config = direct_oidc_config_with_policy(&service.issuer, CLIENT, CONSOLE, &claim_policy).unwrap();
    let (console, _) = tokio::join!(
        ConsoleIdentity::discover_with_config(&config, CONSOLE, &tenant, claim_policy, Some(service.ca.as_bytes())),
        service.respond(
            "GET /oidc/.well-known/openid-configuration",
            "200 OK",
            service.metadata()
        ),
    );
    let console = console.unwrap();
    let login = async |patch: Value| {
        issuer::exchange(&console, &service, Some("select_account"), "openid email", |nonce| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
            let mut token = claims(&service.issuer, now);
            token["nonce"] = json!(nonce);
            token["email"] = json!("person@example");
            token["email_verified"] = json!(true);
            token["groups"] = json!(["other", "console-member"]);
            token["amr"] = json!(["otp", "pwd"]);
            token
                .as_object_mut()
                .unwrap()
                .extend(patch.as_object().unwrap().clone());
            (sign(&service, &token), signing_keys(&service), now)
        })
        .await
    };
    let active = login(json!({})).await.unwrap();
    assert!(console.authenticate(&cookie_headers(&active)).is_some());
    assert!(login(json!({"groups": "console-member"})).await.is_ok());
    for patch in [
        json!({"aud": [CLIENT, "other"]}),
        json!({"azp": "another-client"}),
        json!({"email": " "}),
        json!({"email_verified": false}),
        json!({"email_verified": "true"}),
        json!({"amr": ["pwd"]}),
        json!({"amr": ["otp"]}),
        json!({"groups": null, "roles": ["console-member"]}),
        json!({"groups": {"roles": ["console-member"]}}),
        json!({"groups": ["console-member-admin"]}),
        json!({"groups": [false, "console-member"]}),
        json!({"groups": "Console-member"}),
    ] {
        assert!(matches!(login(patch).await, Err(OidcError::Rejected)));
    }
}

#[tokio::test]
async fn sign_in_can_require_a_standard_authentication_method_without_email() {
    let service = Issuer::new().await;
    let tenant = tenant();
    let otp = ClaimMatcher::new(WellKnownClaim::Amr, "otp");
    let claim_policy = ClaimPolicy::default().require(otp);
    let config = direct_oidc_config(&service.issuer, CLIENT, CONSOLE).unwrap();
    let (console, _) = tokio::join!(
        ConsoleIdentity::discover_with_config(&config, CONSOLE, &tenant, claim_policy, Some(service.ca.as_bytes())),
        service.respond(
            "GET /oidc/.well-known/openid-configuration",
            "200 OK",
            service.metadata()
        ),
    );
    let console = console.unwrap();
    let login = async |methods: Value| {
        issuer::exchange(&console, &service, Some("select_account"), "openid", |nonce| {
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
            let mut token = claims(&service.issuer, now);
            token["nonce"] = json!(nonce);
            token["amr"] = methods;
            (sign(&service, &token), signing_keys(&service), now)
        })
        .await
    };
    assert!(login(json!(["pwd", "otp"])).await.is_ok());
    assert!(matches!(login(json!(["pwd"])).await, Err(OidcError::Rejected)));
}

#[tokio::test]
async fn first_login_with_a_new_signing_key_id_refreshes_cached_issuer_keys() {
    let mut service = Issuer::new().await;
    let (console, headers) = service.operator(&tenant(), "owner.example").await;
    let owner = console.authenticate(&headers).unwrap();

    service.signing_key = issuer::new_signing_key();
    service.key_id = "rotated";
    let active = complete(&service, &console, "owner.example", Proof::Signed, None)
        .await
        .unwrap();
    assert_eq!(console.authenticate(&cookie_headers(&active)), Some(owner));
}

#[tokio::test]
async fn local_sign_in_allows_issuer_sso_and_requires_the_configured_subject() {
    let service = Issuer::new().await;
    let tenant = tenant();
    let (console, headers) = service.operator(&tenant, "owner.example").await;
    assert_eq!(console.issuer(), service.issuer);
    for (subject, proof) in [("other.example", Proof::Signed), ("owner.example", Proof::WrongNonce)] {
        assert!(matches!(
            complete(&service, &console, subject, proof, None).await,
            Err(OidcError::Rejected)
        ));
    }
    let expected = a2a_auth_callout::TenantMembership::for_oidc_subject(
        a2a_auth_callout::TenantAccount::parse(tenant.as_str()).unwrap(),
        &OidcIssuerUrl::parse(&service.issuer).unwrap(),
        &a2a_auth_callout::jwt::ExternalSubject::new("owner.example").unwrap(),
    )
    .unwrap();
    assert_eq!(console.authenticate(&headers).as_ref(), Some(expected.principal()));
    assert!(console.binding(&headers).is_some());
    assert!(console.remaining(&headers).is_some());
    assert!(console.credential(&headers).is_some());
    let _ = console.logout(&headers);
    assert!(console.credential(&headers).is_none());
    assert!(console.authenticate(&headers).is_none());
    assert!(console.binding(&headers).is_none());
    assert!(console.remaining(&headers).is_none());
}

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        redundant_module_path,
        reason = "keep browser integration tests grouped under the OIDC test directory"
    )
)]
#[path = "tests/browser_tests.rs"]
mod browser_tests;
