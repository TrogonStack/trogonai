mod grants_tests;
mod handoff_tests;

use std::{num::NonZeroU32, sync::Arc};

use a2a_auth_callout::credentials::oidc::{JwksOidcVerifier, OidcIssuerUrl};
use anyhow::Result;
use async_nats::jetstream::{self, kv};
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request, StatusCode, header},
};
use buffa::{Message, MessageField};
use tower::ServiceExt;
use trogon_dashboard_auth::{DashboardAuthentication, proxy::TrustedProxy};
use trogon_decider_nats::{StreamSubject, append_stream};
use trogon_decider_runtime::{CommandPrincipal, Event, EventEncode, EventType, Headers, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_project_membership_domain::{PROJECT_MEMBERSHIP_BUCKET, ProjectRole, membership_key_for};
use trogon_session_plan::wire::agent::__buffa::oneof::agent_event::Event as RegistryChange;
use trogon_session_plan::{
    AgentRegistryEvent, AgentRevisionHistoryConfig, AgentRevisionStreamId, provision_agent_revision_history_stream,
    wire::agent,
};
use trogon_team_service::TeamCaller;
use trogonai_proto::teams::{
    AddMemberRequest, AddMemberResponse, AgentId, CreateTeamRequest, CreateTeamResponse, GetTeamRequest,
    GetTeamResponse, ProjectId, RemoveMemberRequest, RemoveMemberResponse, TeamId, TenantId,
};

use super::{
    constants::{ADD_MEMBER, CREATE_TEAM, GET_TEAM, REMOVE_MEMBER},
    router, status_routes,
};
use crate::check::LIVENESS_PATH;

#[tokio::test]
async fn status_reports_only_an_empty_ok() -> Result<()> {
    for method in [axum::http::Method::GET, axum::http::Method::HEAD] {
        let response = status_routes()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(LIVENESS_PATH)
                    .body(Body::empty())?,
            )
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(to_bytes(response.into_body(), usize::MAX).await?.is_empty());
    }
    Ok(())
}

fn viewer(origin: &str) -> Result<(TrustedProxy, HeaderMap)> {
    let (proxy, [headers]) = viewers(origin, ["viewer"])?;
    Ok((proxy, headers))
}

fn viewers<const N: usize>(origin: &str, subjects: [&str; N]) -> Result<(TrustedProxy, [HeaderMap; N])> {
    let issuer = "https://issuer.example";
    let audience = "console";
    let auth = DashboardAuthentication::trusted_proxy("teams", "edge", issuer, audience, origin)?;
    let (jwks, headers) = handoff_tests::issuer::signed_subjects(issuer, audience, subjects)?;
    let verifier = JwksOidcVerifier::with_static_jwks(
        OidcIssuerUrl::parse(issuer)?,
        vec![audience.into()],
        serde_json::from_value(jwks)?,
    );
    let proxy = TrustedProxy::with_verifier(&auth, "demo", Arc::new(verifier))?;
    Ok((proxy, headers))
}

async fn record_agent(
    js: &jetstream::Context,
    registry: &AgentRevisionHistoryConfig,
    previous: u64,
    change: RegistryChange,
) -> Result<()> {
    let subject = StreamSubject::new(registry.subject_for(&AgentRevisionStreamId::new("sol")?))?;
    let event = AgentRegistryEvent(agent::AgentEvent { event: Some(change) });
    append_stream(
        js,
        subject,
        Some(previous),
        &[Event {
            id: format!("{:032x}", previous + 1).parse()?,
            r#type: event.event_type()?.to_owned(),
            content: event.encode()?,
            headers: Headers::empty(),
        }],
    )
    .await?;
    Ok(())
}

async fn provision_sol(js: &jetstream::Context, registry: &AgentRevisionHistoryConfig) -> Result<()> {
    provision_agent_revision_history_stream(js, registry).await?;
    record_agent(
        js,
        registry,
        0,
        RegistryChange::AgentProvisioned(Box::new(agent::AgentProvisioned {
            agent_id: "sol".into(),
            parent: "shop".into(),
            revision: 1,
            configuration_ref: agent::AgentConfigurationRef {
                configuration_digest: agent::Digest {
                    algorithm: "sha256".into(),
                    value: vec![1; 32],
                }
                .into(),
            }
            .into(),
            public_identity_key: agent::Ed25519PublicJwk { x: "A".repeat(43) }.into(),
            ..Default::default()
        })),
    )
    .await
}

fn team_ids() -> (ProjectId, TeamId) {
    (
        ProjectId { value: "shop".into() },
        TeamId {
            value: Some("checkout".into()),
        },
    )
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
    let app = router(service, proxy, origin.into(), tenant, None, false);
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
    for path in [CREATE_TEAM, ADD_MEMBER, REMOVE_MEMBER] {
        assert_eq!(
            app.clone().oneshot(request(path)?).await?.status(),
            StatusCode::NOT_FOUND,
            "{path} stays closed without --manage-team-membership"
        );
    }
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

#[tokio::test]
async fn signed_admins_edit_membership_with_revision_fences_and_lose_access_on_revocation() -> Result<()> {
    let origin = "https://console.example";
    let (proxy, [admin_headers, member_headers]) = viewers(origin, ["admin", "member"])?;
    let admin = proxy
        .authenticate(&admin_headers)
        .await?
        .credential()
        .claims()
        .subject_principal()?;
    let member = proxy
        .authenticate(&member_headers)
        .await?
        .credential()
        .claims()
        .subject_principal()?;
    let server = JetStreamTestServer::start_with_atomic_batches().await;
    let js = server.jetstream().await;
    let registry = AgentRevisionHistoryConfig::new("REGISTRY", "fixture.registry", 1)?;
    provision_sol(&js, &registry).await?;
    let hierarchy = js
        .create_key_value(kv::Config {
            bucket: "RESOURCE_HIERARCHY".into(),
            history: 1,
            ..Default::default()
        })
        .await?;
    hierarchy.put("projects.64656d6f.73686f70", "live".into()).await?;
    hierarchy.put("agents.64656d6f.736f6c", "shop".into()).await?;
    let roles = js
        .create_key_value(kv::Config {
            bucket: PROJECT_MEMBERSHIP_BUCKET.into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    let admin_key = membership_key_for("shop", admin.principal_id().as_str());
    let member_key = membership_key_for("shop", member.principal_id().as_str());
    roles
        .put(&admin_key, ProjectRole::Administrator.as_str().into())
        .await?;
    roles.put(&member_key, ProjectRole::Member.as_str().into()).await?;
    let tenant = TenantId { value: "demo".into() };
    let (project, team) = team_ids();
    let service = crate::open(
        js,
        tenant.clone(),
        project.clone(),
        registry,
        NonZeroU32::new(1_048_576).ok_or_else(|| anyhow::anyhow!("capacity"))?,
    )
    .await?;
    let app = router(service, proxy, origin.into(), tenant, None, true);
    let post = |headers: &HeaderMap, path: &str, body: Vec<u8>| {
        Request::post(path)
            .header(header::ORIGIN, origin)
            .header(header::CONTENT_TYPE, "application/proto")
            .header("connect-protocol-version", "1")
            .header(header::AUTHORIZATION, headers[header::AUTHORIZATION].clone())
            .body(Body::from(body))
    };
    let create = CreateTeamRequest {
        project_id: MessageField::some(project.clone()),
        team_id: MessageField::some(team.clone()),
    };
    assert_eq!(
        app.clone()
            .oneshot(post(&member_headers, CREATE_TEAM, create.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let created = app
        .clone()
        .oneshot(post(&admin_headers, CREATE_TEAM, create.encode_to_vec())?)
        .await?;
    assert_eq!(created.status(), StatusCode::OK);
    let created = CreateTeamResponse::decode_from_slice(&to_bytes(created.into_body(), 4096).await?)?;
    assert_eq!(created.team.revision, Some(1));
    assert!(created.team.member_ids.is_empty());

    let mut add = AddMemberRequest {
        project_id: MessageField::some(project.clone()),
        team_id: MessageField::some(team.clone()),
        expected_revision: Some(1),
        agent_id: MessageField::some(AgentId { value: "sol".into() }),
    };
    assert_eq!(
        app.clone()
            .oneshot(post(&member_headers, ADD_MEMBER, add.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let added = app
        .clone()
        .oneshot(post(&admin_headers, ADD_MEMBER, add.encode_to_vec())?)
        .await?;
    assert_eq!(added.status(), StatusCode::OK);
    let team_state = AddMemberResponse::decode_from_slice(&to_bytes(added.into_body(), 4096).await?)?.team;
    assert_eq!(team_state.revision, Some(2));
    assert_eq!(team_state.member_ids, [AgentId { value: "sol".into() }]);

    let remove = RemoveMemberRequest {
        project_id: MessageField::some(project.clone()),
        team_id: MessageField::some(team.clone()),
        expected_revision: Some(2),
        agent_id: MessageField::some(AgentId { value: "sol".into() }),
    };
    assert_eq!(
        app.clone()
            .oneshot(post(&member_headers, REMOVE_MEMBER, remove.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    let removed = app
        .clone()
        .oneshot(post(&admin_headers, REMOVE_MEMBER, remove.encode_to_vec())?)
        .await?;
    assert_eq!(removed.status(), StatusCode::OK);
    let removed = RemoveMemberResponse::decode_from_slice(&to_bytes(removed.into_body(), 4096).await?)?.team;
    assert_eq!(removed.revision, Some(3));
    assert!(removed.member_ids.is_empty());

    // Sol rejoins at revision 4. A delayed removal still fenced at revision 2 must abort.
    add.expected_revision = Some(3);
    let rejoined = app
        .clone()
        .oneshot(post(&admin_headers, ADD_MEMBER, add.encode_to_vec())?)
        .await?;
    assert_eq!(rejoined.status(), StatusCode::OK);
    let rejoined = AddMemberResponse::decode_from_slice(&to_bytes(rejoined.into_body(), 4096).await?)?.team;
    assert_eq!(rejoined.revision, Some(4));
    assert_eq!(
        app.clone()
            .oneshot(post(&admin_headers, REMOVE_MEMBER, remove.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let get = GetTeamRequest {
        project_id: MessageField::some(project.clone()),
        team_id: MessageField::some(team.clone()),
    };
    let current = app
        .clone()
        .oneshot(post(&admin_headers, GET_TEAM, get.encode_to_vec())?)
        .await?;
    assert_eq!(current.status(), StatusCode::OK);
    assert_eq!(
        GetTeamResponse::decode_from_slice(&to_bytes(current.into_body(), 4096).await?)?.team,
        rejoined
    );

    roles.delete(&admin_key).await?;
    assert_eq!(
        app.clone()
            .oneshot(post(&admin_headers, ADD_MEMBER, add.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    hierarchy.delete("projects.64656d6f.73686f70").await?;
    roles
        .put(&admin_key, ProjectRole::Administrator.as_str().into())
        .await?;
    let revoke = RemoveMemberRequest {
        project_id: MessageField::some(project),
        team_id: MessageField::some(team),
        expected_revision: rejoined.revision,
        agent_id: MessageField::some(AgentId { value: "sol".into() }),
    };
    assert_eq!(
        app.clone()
            .oneshot(post(&admin_headers, REMOVE_MEMBER, revoke.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        app.oneshot(post(&member_headers, GET_TEAM, get.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}
