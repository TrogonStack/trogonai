mod handoff_tests;

use std::{num::NonZeroU32, sync::Arc, time::UNIX_EPOCH};

use a2a_auth_callout::credentials::oidc::{JwksOidcVerifier, OidcIssuerUrl};
use anyhow::Result;
use async_nats::jetstream::kv;
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use buffa::{Message, MessageField};
use jsonwebtoken::{Algorithm, EncodingKey, Header, encode};
use rand_core::OsRng;
use rsa::{RsaPrivateKey, pkcs1::EncodeRsaPrivateKey, traits::PublicKeyParts};
use serde_json::json;
use tower::ServiceExt;
use trogon_dashboard_auth::{DashboardAuthentication, proxy::TrustedProxy};
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::{AgentRevisionHistoryConfig, provision_agent_revision_history_stream};
use trogon_team_service::TeamCaller;
use trogonai_proto::teams::{CreateTeamRequest, GetTeamRequest, GetTeamResponse, ProjectId, TeamId, TenantId};

use super::{constants::GET_TEAM, router};

fn viewer(origin: &str) -> Result<(TrustedProxy, HeaderMap)> {
    let (proxy, [headers]) = viewers(origin, ["viewer"])?;
    Ok((proxy, headers))
}

fn viewers<const N: usize>(origin: &str, subjects: [&str; N]) -> Result<(TrustedProxy, [HeaderMap; N])> {
    let issuer = "https://issuer.example";
    let audience = "console";
    let auth = DashboardAuthentication::trusted_proxy("teams", "edge", issuer, audience, origin)?;
    let (jwks, headers) = signed_subjects(issuer, audience, subjects)?;
    let verifier = JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(issuer)?,
        vec![audience.into()],
        serde_json::from_value(jwks)?,
    );
    let proxy = TrustedProxy::with_verifier(&auth, "demo", Arc::new(verifier))?;
    Ok((proxy, headers))
}

fn signed_viewer(issuer: &str, audience: &str) -> Result<(serde_json::Value, HeaderMap)> {
    let (jwks, [headers]) = signed_subjects(issuer, audience, ["viewer"])?;
    Ok((jwks, headers))
}

/// Signs distinct OIDC subjects with one fixture RSA key so they share a JWKS.
fn signed_subjects<const N: usize>(
    issuer: &str,
    audience: &str,
    subjects: [&str; N],
) -> Result<(serde_json::Value, [HeaderMap; N])> {
    anyhow::ensure!(!subjects.is_empty(), "at least one subject");
    let key = RsaPrivateKey::new(&mut OsRng, 2048)?;
    let jwks = json!({"keys": [{
        "kty":"RSA","alg":"RS256","kid":"fixture","use":"sig",
        "n":URL_SAFE_NO_PAD.encode(key.n().to_bytes_be()),
        "e":URL_SAFE_NO_PAD.encode(key.e().to_bytes_be()),
    }]});
    let mut metadata = Header::new(Algorithm::RS256);
    metadata.kid = Some("fixture".into());
    let now = UNIX_EPOCH.elapsed()?.as_secs();
    let encoding = EncodingKey::from_rsa_der(key.to_pkcs1_der()?.as_bytes());
    let mut headers = std::array::from_fn(|_| HeaderMap::new());
    for (subject, map) in subjects.into_iter().zip(&mut headers) {
        anyhow::ensure!(!subject.trim().is_empty(), "blank subject");
        let claims = json!({"iss":issuer, "aud":audience, "sub":subject, "iat":now, "exp":now+600});
        let token = encode(&metadata, &claims, &encoding)?;
        let mut bearer = format!("Bearer {token}").parse::<axum::http::HeaderValue>()?;
        bearer.set_sensitive(true);
        map.insert(header::AUTHORIZATION, bearer);
    }
    Ok((jwks, headers))
}

#[tokio::test]
async fn console_reads_only_as_the_verified_bus_principal_and_rechecks_revocation() -> Result<()> {
    let origin = "https://console.example";
    let (proxy, headers) = viewer(origin)?;
    let viewer = proxy
        .authenticate(&headers)
        .await?
        .credential()
        .claims()
        .subject_principal()?;
    assert_ne!(viewer.principal_id().as_str(), "viewer");
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let registry = AgentRevisionHistoryConfig::new("REGISTRY", "fixture.registry", 1)?;
    provision_agent_revision_history_stream(&js, &registry).await?;
    let hierarchy = js
        .create_key_value(kv::Config {
            bucket: "RESOURCE_HIERARCHY".into(),
            history: 1,
            ..Default::default()
        })
        .await?;
    hierarchy.put("projects.64656d6f.73686f70", "live".into()).await?;
    let roles = js
        .create_key_value(kv::Config {
            bucket: PROJECT_MEMBERSHIP_BUCKET.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    roles
        .put(
            membership_key_for("shop", "viewer"),
            ProjectRole::Administrator.as_str().into(),
        )
        .await?;
    let tenant = TenantId { value: "demo".into() };
    let project = ProjectId { value: "shop".into() };
    let service = crate::open(
        js,
        tenant.clone(),
        project.clone(),
        registry,
        NonZeroU32::new(1_048_576).ok_or_else(|| anyhow::anyhow!("capacity"))?,
    )
    .await?;
    let query = GetTeamRequest {
        project_id: MessageField::some(project),
        team_id: MessageField::some(TeamId {
            value: Some("checkout".into()),
        }),
    };
    let admin = TeamCaller::new(
        tenant.clone(),
        CommandPrincipal::new(PrincipalKind::Person, PrincipalId::new("viewer")?),
    );
    let created = service
        .create_team(
            &admin,
            CreateTeamRequest {
                project_id: query.project_id.clone(),
                team_id: query.team_id.clone(),
            },
        )
        .await?;
    let app = router(service, proxy, origin.into(), tenant, None);
    let request = |path: &str| {
        Request::post(path)
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/proto")
            .header("connect-protocol-version", "1")
            .header("x-forwarded-user", "viewer")
            .header(header::AUTHORIZATION, headers[header::AUTHORIZATION].clone())
            .body(Body::from(query.encode_to_vec()))
    };
    let mut missing = request(GET_TEAM)?;
    missing.headers_mut().remove(header::AUTHORIZATION);
    assert_eq!(app.clone().oneshot(missing).await?.status(), StatusCode::UNAUTHORIZED);
    let mut ambiguous = request(GET_TEAM)?;
    ambiguous.headers_mut().append(header::ORIGIN, origin.parse()?);
    assert_eq!(app.clone().oneshot(ambiguous).await?.status(), StatusCode::FORBIDDEN);
    let command = request("/trogonai.teams.v1alpha1.TeamService/CreateTeam")?;
    assert_eq!(app.clone().oneshot(command).await?.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        app.clone().oneshot(request(GET_TEAM)?).await?.status(),
        StatusCode::FORBIDDEN
    );
    let key = membership_key_for("shop", viewer.principal_id().as_str());
    roles.put(&key, ProjectRole::Member.as_str().into()).await?;
    let response = app.clone().oneshot(request(GET_TEAM)?).await?;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = to_bytes(response.into_body(), 4096).await?;
    assert_eq!(GetTeamResponse::decode_from_slice(&body)?.team, created.team);
    roles.delete(&key).await?;
    assert_eq!(app.oneshot(request(GET_TEAM)?).await?.status(), StatusCode::FORBIDDEN);
    Ok(())
}
