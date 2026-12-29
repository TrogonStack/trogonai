mod roundtrip_tests;
use super::*;
use trogon_decider_runtime::{CommandPrincipal, PrincipalKind};
use trogon_peer::{CallerId, TenantId as PeerTenantId, TrustedPeerOwner};
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::teams::{
    DecideSessionToolPermissionRequest, GetSessionToolPermissionRequest, RequestSessionToolPermissionRequest,
};

const GET: &str = "/trogonai.teams.v1alpha1.TeamToolPermissionService/GetSessionToolPermission";
const DECIDE: &str = "/trogonai.teams.v1alpha1.TeamToolPermissionService/DecideSessionToolPermission";
const REQUEST: &str = "/trogonai.teams.v1alpha1.TeamToolPermissionService/RequestSessionToolPermission";

async fn invoke(
    app: &Router,
    operator: &Operator,
    path: &str,
    body: &impl Message,
    expected: StatusCode,
) -> Result<Vec<u8>> {
    let response = app.clone().oneshot(operator.post(path, body.encode_to_vec())?).await?;
    assert_eq!(response.status(), expected, "{path}");
    if expected == StatusCode::OK {
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    Ok(to_bytes(response.into_body(), 65536).await?.to_vec())
}

async fn person(operator: &Operator) -> Result<TeamCaller> {
    let actor = operator
        .proxy
        .authenticate(&operator.headers)
        .await?
        .credential()
        .claims()
        .subject_principal()?;
    Ok(TeamCaller::new(
        setup::tenant(),
        CommandPrincipal::new(PrincipalKind::Person, actor.principal_id()),
    ))
}

#[tokio::test]
async fn session_tool_permissions_stay_disabled_until_opted_in() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    assert!(!host.tool_permissions_enabled());
    assert!(
        host.register_tool_permissions(&service).await.is_err(),
        "disabled hosts must refuse TeamToolPermissionService registration"
    );
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    let get = GetSessionToolPermissionRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some("handoff-1".into()),
        operation_id: Some("operation-1".into()),
        ..Default::default()
    };
    invoke(&app, &operator, GET, &get, StatusCode::NOT_FOUND).await?;
    invoke(
        &app,
        &operator,
        DECIDE,
        &DecideSessionToolPermissionRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            handoff_id: Some("handoff-1".into()),
            operation_id: Some("operation-1".into()),
            request_id: Some("request-1".into()),
            expected_revision: Some(1),
            decision: Some("deny".into()),
        },
        StatusCode::NOT_FOUND,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn transport_rejects_the_wrong_actor_for_session_tool_permissions() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.tool_permission_host().await?;
    let server = host.register_tool_permissions(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    let owner = TrustedPeerOwner::new(PeerTenantId::new("demo")?, CallerId::new("remy")?);
    let caller = person(&operator).await?;

    assert!(matches!(
        host.worker_tool_permission(&owner, "DecideSessionToolPermission", &[])
            .await,
        Err(TeamServiceError::Denied)
    ));
    assert!(matches!(
        host.person_tool_permission(
            &caller,
            "RequestSessionToolPermission",
            &RequestSessionToolPermissionRequest {
                handoff_id: Some("handoff-1".into()),
                operation_id: Some("operation-1".into()),
                peer_id: Some("peer".into()),
                connector_id: Some("connector".into()),
                generation: Some(1),
            }
            .encode_to_vec(),
        )
        .await,
        Err(TeamServiceError::Denied)
    ));
    invoke(
        &app,
        &operator,
        REQUEST,
        &RequestSessionToolPermissionRequest {
            handoff_id: Some("handoff-1".into()),
            operation_id: Some("operation-1".into()),
            peer_id: Some("peer".into()),
            connector_id: Some("connector".into()),
            generation: Some(1),
        },
        StatusCode::NOT_FOUND,
    )
    .await?;

    drop(server);
    Ok(())
}
