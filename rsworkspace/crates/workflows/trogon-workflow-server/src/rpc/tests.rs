use super::*;

#[test]
fn review_authority_is_distinct_from_run_management() {
    assert!(Role::Reviewer.permits(Access::Review));
    assert!(!Role::Operator.permits(Access::Review));
    assert!(!Role::Viewer.permits(Access::Operate));
    assert!(!Role::Reviewer.permits(Access::Manage));
}

#[test]
fn ambient_authentication_requires_a_single_matching_origin() {
    let mut headers = HeaderMap::new();
    let expected = "https://console.example.com";
    assert!(!same_origin(&headers, expected));
    headers.insert(ORIGIN, expected.parse().unwrap());
    assert!(same_origin(&headers, expected));
    headers.append(ORIGIN, "https://other.example.com".parse().unwrap());
    assert!(!same_origin(&headers, expected));
}

use a2a_auth_callout::credentials::oidc::{JwksOidcVerifier, OidcIssuerUrl};
use axum::body::{Body, to_bytes};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::Message;
use http::{Request, StatusCode};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::json;
use std::time::UNIX_EPOCH;
use tower::ServiceExt;
use trogon_dashboard_auth::DashboardAuthentication;

#[tokio::test]
async fn binary_connect_admits_only_signed_tenant_members_and_rejects_cross_origin_writes() -> Result<()> {
    let root = tempfile::tempdir()?;
    let issuer = "https://issuer.example.com";
    let origin = "https://console.example.com";
    let config = DashboardAuthentication::trusted_proxy("workflows", "edge", issuer, "console", origin)?;
    let key = RsaPrivateKey::new(&mut rand_core::OsRng, 2048)?;
    let jwks = json!({"keys":[{"kty":"RSA","alg":"RS256","kid":"test","use":"sig",
      "n":URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),"e":URL_SAFE_NO_PAD.encode(key.e().to_bytes_be())}]});
    let verifier = JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(issuer)?,
        vec!["console".into()],
        serde_json::from_value(jwks)?,
    );
    let proxy = TrustedProxy::with_verifier(&config, "tenant", Arc::new(verifier))?;
    let engine = Arc::new(Engine::open(
        root.path(),
        "tenant",
        serde_json::from_str("{}")?,
        root.path().join("absent"),
        None,
    )?);
    let router = crate::router(Arc::new(Gateway {
        engine,
        proxy,
        origin: origin.into(),
        members: BTreeMap::from([("owner".into(), Role::Admin), ("reader".into(), Role::Viewer)]),
    }));
    let health = router
        .clone()
        .oneshot(Request::get("/healthz").body(Body::empty())?)
        .await?;
    assert_eq!(health.status(), StatusCode::OK);
    assert!(to_bytes(health.into_body(), 1).await?.is_empty());
    let post = |method: &str, subject: &str, from: &str, body: Vec<u8>| {
        let now = UNIX_EPOCH.elapsed().unwrap().as_secs();
        let mut header = Header::new(Algorithm::RS256);
        header.kid = Some("test".into());
        let claims = json!({"iss":issuer,"aud":"console","sub":subject,"exp":now+60,"iat":now,"jti":"request"});
        let bearer = encode(
            &header,
            &claims,
            &EncodingKey::from_rsa_der(key.to_pkcs1_der().unwrap().as_bytes()),
        )
        .unwrap();
        let url = format!("/{}/{method}", api::WORKFLOW_MANAGEMENT_SERVICE_SERVICE_NAME);
        let request = Request::post(url)
            .header("origin", from)
            .header("authorization", format!("Bearer {bearer}"))
            .header("content-type", "application/proto")
            .header("connect-protocol-version", "1")
            .body(Body::from(body))
            .unwrap();
        router.clone().oneshot(request)
    };
    let body = api::SaveWorkflowRequest {
        name: "check".into(),
        recipe: "name: check\nsteps: [{type: approval, id: ready, prompt: Ready}]".into(),
        ..Default::default()
    }
    .encode_to_vec();
    for (member, from) in [
        ("reader", origin),
        ("unlisted", origin),
        ("owner", "https://other.example.com"),
    ] {
        let response = post("SaveWorkflow", member, from, body.clone()).await?;
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }
    let response = post("SaveWorkflow", "owner", origin, body).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let response = post("ListWorkflows", "reader", origin, Vec::new()).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let list = api::ListWorkflowsResponse::decode_from_slice(&to_bytes(response.into_body(), 8192).await?)?;
    assert_eq!(list.workflows.len(), 1);
    assert_eq!(list.workflows[0].name, "check");
    Ok(())
}
