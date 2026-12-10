#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::{
    sync::Arc,
    time::{Duration, SystemTime},
};

use axum::{body::Body, http::Request};
use http_body_util::BodyExt;
use tower::ServiceExt;

use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde_json::Value;
use trogon_key_management::{
    AuthenticatedBinding, BindingVersion, KeyPurpose, KeyRef, ResourceId, ResourceTypeId, TenantId,
    test_support::{InMemorySigningKeys, TestKeyState},
};
use trogon_wag_issuer::{
    AgentSubject, GrantRequest, GrantTarget, IssueError, IssuerUrl, StaticGrantPolicy, WagIssuer,
    constants::{PUBLISH_LEAD, WAG_TYP},
    router,
};

const ISSUER: &str = "https://identity.trogon.test/issuers/acme";
const AS: &str = "https://auth.tickets.test/tenants/acme";
const RESOURCE: &str = "https://tickets.test/mcp";

fn start() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)
}

fn agent(tenant: &str) -> AgentSubject {
    AgentSubject::new("trogon.test", tenant, "triage-7").unwrap()
}

struct Fixture {
    issuer: WagIssuer<InMemorySigningKeys, StaticGrantPolicy>,
    key: KeyRef,
}

fn binding() -> AuthenticatedBinding {
    AuthenticatedBinding::new(
        TenantId::new("acme").unwrap(),
        ResourceTypeId::new("workload-grant-issuer").unwrap(),
        ResourceId::new("acme").unwrap(),
        KeyPurpose::new("grant-signing").unwrap(),
        BindingVersion::new(1).unwrap(),
    )
}

fn fixture() -> Fixture {
    let binding = binding();
    let keys = InMemorySigningKeys::default();
    let key = KeyRef::new("acme-grants").unwrap();
    keys.install_key(
        key.clone(),
        binding.tenant().clone(),
        binding.purpose().clone(),
        start(),
    )
    .unwrap();
    let mut policy = StaticGrantPolicy::default();
    policy.allow(
        agent("acme"),
        GrantTarget::new(RESOURCE, IssuerUrl::new(AS).unwrap(), vec!["tickets:write".into()]),
    );
    Fixture {
        issuer: WagIssuer::new(IssuerUrl::new(ISSUER).unwrap(), keys, key.clone(), binding, policy),
        key,
    }
}

fn request(agent: &AgentSubject) -> GrantRequest<'_> {
    GrantRequest {
        agent,
        resource: RESOURCE,
        audience: AS,
    }
}

/// Verifies like an independent receiver: key set from the issuer's
/// documents, `kid` selects the key, standard JWT checks at `now`.
async fn verify(fixture: &Fixture, grant: &str, now: SystemTime) -> (String, Value) {
    let documents = fixture.issuer.documents(now).await.unwrap();
    let set: JwkSet = serde_json::from_value(serde_json::to_value(&documents.key_set).unwrap()).unwrap();
    let header = decode_header(grant).unwrap();
    let kid = header.kid.clone().unwrap();
    let jwk = set.find(&kid).expect("the grant's kid is published");
    let mut validation = Validation::new(Algorithm::ES256);
    validation.set_audience(&[AS]);
    validation.set_issuer(&[ISSUER]);
    validation.validate_nbf = true;
    // Check the claims' times against `now`, not the wall clock.
    validation.validate_exp = false;
    let claims = decode::<Value>(grant, &DecodingKey::from_jwk(jwk).unwrap(), &validation)
        .unwrap()
        .claims;
    assert_eq!(header.typ.as_deref(), Some(WAG_TYP));
    (kid, claims)
}

#[tokio::test]
async fn a_grant_verifies_under_the_published_key_set_with_the_wag_shape() {
    let fixture = fixture();
    let agent = agent("acme");
    let now = start() + Duration::from_secs(5);
    let grant = fixture.issuer.issue(&request(&agent), now).await.unwrap();
    let (_, claims) = verify(&fixture, grant.expose(), now).await;
    let iat = claims["iat"].as_u64().unwrap();
    assert_eq!(claims["sub"], "wimse://trogon.test/tenants/acme/agents/triage-7");
    assert_eq!(claims["aud"], AS, "a single audience string");
    assert_eq!(claims["exp"].as_u64().unwrap() - iat, 60);
    assert_eq!(iat - claims["nbf"].as_u64().unwrap(), 15);
    assert_eq!(claims["scope"], "tickets:write");
    assert_eq!(claims["tenant"], "acme");
    assert_eq!(claims["agent_id"], "triage-7");
    assert_eq!(grant.expires_at(), now + Duration::from_secs(60));
    let again = fixture.issuer.issue(&request(&agent), now).await.unwrap();
    let (_, second) = verify(&fixture, again.expose(), now).await;
    assert_ne!(claims["jti"], second["jti"], "every grant is fresh");
    assert!(
        !format!("{grant:?}").contains(grant.expose()),
        "Debug never shows the grant"
    );
}

#[tokio::test]
async fn the_agent_names_a_resource_and_never_chooses_the_audience() {
    let fixture = fixture();
    let agent = agent("acme");
    let wrong_audience = GrantRequest {
        audience: "https://evil.test",
        ..request(&agent)
    };
    assert!(matches!(
        fixture.issuer.issue(&wrong_audience, start()).await,
        Err(IssueError::AudienceMismatch)
    ));
    let unlisted = GrantRequest {
        resource: "https://other.test/mcp",
        ..request(&agent)
    };
    assert!(matches!(
        fixture.issuer.issue(&unlisted, start()).await,
        Err(IssueError::NotPermitted)
    ));
    let outsider = AgentSubject::new("trogon.test", "globex", "triage-7").unwrap();
    assert!(matches!(
        fixture.issuer.issue(&request(&outsider), start()).await,
        Err(IssueError::NotPermitted)
    ));
}

#[tokio::test]
async fn a_rotated_version_is_published_a_day_before_it_signs() {
    let fixture = fixture();
    let agent = agent("acme");
    let rotated = start() + Duration::from_secs(3600);
    fixture.issuer.keys().rotate(&fixture.key, rotated).unwrap();

    let before = rotated + Duration::from_secs(60);
    let documents = fixture.issuer.documents(before).await.unwrap();
    let published = serde_json::to_value(&documents.key_set).unwrap();
    assert_eq!(published["keys"].as_array().unwrap().len(), 2);
    let grant = fixture.issuer.issue(&request(&agent), before).await.unwrap();
    let (old_kid, _) = verify(&fixture, grant.expose(), before).await;

    let after = rotated + PUBLISH_LEAD;
    let grant = fixture.issuer.issue(&request(&agent), after).await.unwrap();
    let (new_kid, _) = verify(&fixture, grant.expose(), after).await;
    assert_ne!(old_kid, new_kid);
    // A receiver that cached the set before the switch already holds the new key.
    assert!(
        published["keys"]
            .as_array()
            .unwrap()
            .iter()
            .any(|key| key["kid"] == new_kid.as_str())
    );
}

#[tokio::test]
async fn a_verify_only_key_publishes_but_issues_nothing() {
    let fixture = fixture();
    fixture
        .issuer
        .keys()
        .set_key_state(&fixture.key, TestKeyState::DecryptOnly)
        .unwrap();
    assert!(fixture.issuer.documents(start()).await.is_ok());
    assert!(matches!(
        fixture.issuer.issue(&request(&agent("acme")), start()).await,
        Err(IssueError::Sign(_))
    ));
}

#[tokio::test]
async fn the_discovery_document_is_the_minimal_oidc_shape_receivers_parse() {
    let fixture = fixture();
    let documents = fixture.issuer.documents(start()).await.unwrap();
    assert_eq!(
        serde_json::to_value(&documents.discovery).unwrap(),
        serde_json::json!({
            "issuer": ISSUER,
            "jwks_uri": format!("{ISSUER}/jwks.json"),
            "id_token_signing_alg_values_supported": ["ES256"],
            "response_types_supported": ["id_token"],
            "subject_types_supported": ["public"],
        })
    );
    let key_set = serde_json::to_value(&documents.key_set).unwrap();
    let key = &key_set["keys"][0];
    assert_eq!(
        (key["kty"].as_str(), key["alg"].as_str(), key["use"].as_str()),
        (Some("EC"), Some("ES256"), Some("sig"))
    );
    assert_eq!(documents.cache_control, "public, max-age=300");
}

#[test]
fn identifiers_refuse_what_receivers_cannot_compare_exactly() {
    for bad in [
        " https://identity.test",
        "http://identity.test",
        "https://identity.test/?x=1",
        "https://identity.test/#f",
        "not a url",
    ] {
        assert!(IssuerUrl::new(bad).is_err(), "{bad}");
    }
    assert!(AgentSubject::new("trogon.test", "acme", "a/b").is_err());
    assert!(AgentSubject::new("", "acme", "a").is_err());
}

async fn get(app: &axum::Router, path: &str) -> (u16, String, Value) {
    let response = app
        .clone()
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let cache = response.headers()["cache-control"].to_str().unwrap().to_owned();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    (status, cache, serde_json::from_slice(&body).unwrap_or(Value::Null))
}

#[tokio::test]
async fn the_router_serves_the_documents_a_receiver_fetches() {
    let issuer = fixture().issuer;
    let expected = issuer.documents(SystemTime::now()).await.unwrap();
    let app = router(Arc::new(issuer));

    let (status, cache, discovery) = get(&app, "/.well-known/openid-configuration").await;
    assert_eq!((status, cache.as_str()), (200, "public, max-age=300"));
    assert_eq!(discovery, serde_json::to_value(&expected.discovery).unwrap());
    assert_eq!(discovery["jwks_uri"], format!("{ISSUER}/jwks.json"));

    let (status, cache, key_set) = get(&app, "/jwks.json").await;
    assert_eq!((status, cache.as_str()), (200, "public, max-age=300"));
    assert_eq!(key_set, serde_json::to_value(&expected.key_set).unwrap());
}

#[tokio::test]
async fn a_key_set_custody_cannot_read_is_unavailable_and_never_cached() {
    let missing = WagIssuer::new(
        IssuerUrl::new(ISSUER).unwrap(),
        InMemorySigningKeys::default(),
        KeyRef::new("acme-grants").unwrap(),
        binding(),
        StaticGrantPolicy::default(),
    );

    let (status, cache, _) = get(&router(Arc::new(missing)), "/jwks.json").await;
    assert_eq!((status, cache.as_str()), (503, "no-store"));
}

#[tokio::test]
async fn the_reported_expiry_is_the_grants_exp_even_mid_second() {
    let fixture = fixture();
    let agent = agent("acme");
    let now = start() + Duration::from_millis(900);
    let grant = fixture.issuer.issue(&request(&agent), now).await.unwrap();
    let (_, claims) = verify(&fixture, grant.expose(), now).await;
    let exp = claims["exp"].as_u64().unwrap();
    assert_eq!(grant.expires_at(), SystemTime::UNIX_EPOCH + Duration::from_secs(exp));
}
