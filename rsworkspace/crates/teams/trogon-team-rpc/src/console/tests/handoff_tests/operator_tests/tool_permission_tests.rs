mod channel_post_tests;
mod roundtrip_tests;
use super::*;
use anyhow::anyhow;
use sha2::{Digest as _, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_decider_runtime::{CommandPrincipal, PrincipalKind};
use trogon_peer::{CallerId, TenantId as PeerTenantId, TrustedPeerOwner};
use trogon_team_nats::{
    ProvisionedToolOperation, SessionToolGrantPublisher, SessionToolGrantReceipt, ToolOperationInventory,
    TrustedSessionToolGrant,
};
use trogon_team_rpc::ExactToolExecutionOwner;
use trogon_team_service::{TeamCaller, TeamServiceError};
use trogonai_proto::peers::v1alpha1 as peer;
use trogonai_proto::teams::{
    ConsumeSessionToolPermissionRequest, DecideSessionToolPermissionRequest, GetSessionToolPermissionRequest,
    RequestSessionToolPermissionRequest, SessionToolPermission,
};

const GET: &str = "/trogonai.teams.v1alpha1.TeamToolPermissionService/GetSessionToolPermission";
const DECIDE: &str = "/trogonai.teams.v1alpha1.TeamToolPermissionService/DecideSessionToolPermission";
const REQUEST: &str = "/trogonai.teams.v1alpha1.TeamToolPermissionService/RequestSessionToolPermission";

fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn digest_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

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

async fn issue_grant(
    grants: &SessionToolGrantPublisher,
    operation: &ProvisionedToolOperation,
    operator: &Operator,
) -> Result<SessionToolGrantReceipt> {
    let scope = operation.permission_scope()?;
    Ok(grants
        .issue(&TrustedSessionToolGrant {
            scope,
            person_id: person(operator).await?.principal().id().as_str().to_owned(),
            expires_at: now_ms()? + 300_000,
        })
        .await?)
}

fn get(id: &str, operation_id: &str) -> GetSessionToolPermissionRequest {
    GetSessionToolPermissionRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(id.into()),
        operation_id: Some(operation_id.into()),
        ..Default::default()
    }
}

fn decide(permission: &SessionToolPermission, decision: &str) -> DecideSessionToolPermissionRequest {
    DecideSessionToolPermissionRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: permission.handoff_id.clone(),
        operation_id: permission.operation_id.clone(),
        request_id: permission.request_id.clone(),
        expected_revision: permission.revision,
        decision: Some(decision.into()),
    }
}

fn consume(
    permission: &SessionToolPermission,
    peer_id: Option<String>,
    connector_id: Option<String>,
    generation: Option<u64>,
) -> ConsumeSessionToolPermissionRequest {
    ConsumeSessionToolPermissionRequest {
        handoff_id: permission.handoff_id.clone(),
        operation_id: permission.operation_id.clone(),
        request_id: permission.request_id.clone(),
        expected_revision: permission.revision,
        peer_id,
        connector_id,
        generation,
    }
}

struct ReservedTurn {
    id: String,
    owner: TrustedPeerOwner,
    peer_id: Option<String>,
    connector_id: Option<String>,
    generation: Option<u64>,
    attempt: u32,
}

struct ReservedHandoff {
    id: String,
    owner: TrustedPeerOwner,
    peer_id: Option<String>,
    connector_id: Option<String>,
    generation: Option<u64>,
    operation: ProvisionedToolOperation,
    operation_id: String,
}

async fn reserve_turn(broker: &Broker, host: &Host, key: &str) -> Result<ReservedTurn> {
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let accepted = quinn.send(&assignment(&lead, &reviewer, key)).await?;
    let id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow!("handoff"))?
        .to_owned();
    host.reconcile(0).await?;
    let reference = &reviewer.attachment.attachment_ref;
    let prepare = peer::PrepareBatchRequest {
        attachment_ref: reference.clone(),
        ..Default::default()
    };
    let prepared = remy.prepare_batch(&prepare).await?;
    assert_eq!(prepared.batch.message_ids, [id.as_str()]);
    let reserved = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            reserve_turn_for: Some(id.clone()),
            ..prepare
        })
        .await?;
    let attempt = reserved
        .reserved_turn_attempt
        .ok_or_else(|| anyhow!("reserved turn attempt"))?;
    Ok(ReservedTurn {
        id,
        owner: TrustedPeerOwner::new(PeerTenantId::new("demo")?, CallerId::new("remy")?),
        peer_id: reference.peer_id.clone(),
        connector_id: reference.connector_id.clone(),
        generation: reference.generation,
        attempt,
    })
}

async fn provision_owner(
    setup: &Setup,
    turn: &ReservedTurn,
    tool_call_id: &str,
    operation_name: &str,
    operation_bytes: Vec<u8>,
    argument_bytes: Vec<u8>,
) -> Result<(ReservedHandoff, ExactToolExecutionOwner)> {
    let connector_id = turn.connector_id.as_deref().ok_or_else(|| anyhow!("connector"))?;
    let generation = turn.generation.ok_or_else(|| anyhow!("generation"))?;
    let attachment_id =
        ProvisionedToolOperation::attachment_pin(connector_id, generation, turn.attempt, "quinn", 1, 1)?;
    let operation = ProvisionedToolOperation {
        broker_account: "demo-broker".into(),
        tenant_id: "demo".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: "remy".into(),
        agent_revision: 1,
        managed_session_id: "managed-remy".into(),
        native_session_id: "session-remy".into(),
        installation_id: "installation-remy".into(),
        caller_id: "remy".into(),
        peer_id: turn.peer_id.clone().ok_or_else(|| anyhow!("peer"))?,
        connector_id: connector_id.into(),
        generation,
        handoff_id: turn.id.clone(),
        attachment_id,
        reserved_turn: u64::from(turn.attempt),
        tool_call_id: tool_call_id.into(),
        operation_name: operation_name.into(),
        operation_digest: digest_hex(&operation_bytes),
        arguments_digest: digest_hex(&argument_bytes),
        expires_at_ms: now_ms()? + 300_000,
    };
    let operation_id = operation.operation_id()?;
    let inventory = ToolOperationInventory::open(&setup.js).await?;
    assert!(
        ExactToolExecutionOwner::register(inventory, operation.clone(), operation_bytes.clone(), b"other".to_vec(),)
            .await
            .is_err()
    );
    let inventory = ToolOperationInventory::open(&setup.js).await?;
    assert!(inventory.resolve(&operation_id).await.is_err());
    let executor =
        ExactToolExecutionOwner::register(inventory, operation.clone(), operation_bytes, argument_bytes).await?;
    Ok((
        ReservedHandoff {
            id: turn.id.clone(),
            owner: turn.owner.clone(),
            peer_id: turn.peer_id.clone(),
            connector_id: turn.connector_id.clone(),
            generation: turn.generation,
            operation,
            operation_id,
        },
        executor,
    ))
}

fn request(handoff: &ReservedHandoff) -> Vec<u8> {
    RequestSessionToolPermissionRequest {
        handoff_id: Some(handoff.id.clone()),
        operation_id: Some(handoff.operation_id.clone()),
        peer_id: handoff.peer_id.clone(),
        connector_id: handoff.connector_id.clone(),
        generation: handoff.generation,
    }
    .encode_to_vec()
}

// Production connectors renew the attachment while waiting for a human.
// Keep this future scoped to the test, and propagate any heartbeat failure.
async fn maintain_attachment(broker: &Broker, handoff: &ReservedHandoff) -> Result<()> {
    let rpc = broker.rpc("remy").await?;
    let request = peer::HeartbeatRequest {
        attachment_ref: peer::AttachmentRef {
            peer_id: handoff.peer_id.clone(),
            connector_id: handoff.connector_id.clone(),
            generation: handoff.generation,
        }
        .into(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into()),
        ..Default::default()
    };
    loop {
        rpc.heartbeat(&request).await?;
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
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
