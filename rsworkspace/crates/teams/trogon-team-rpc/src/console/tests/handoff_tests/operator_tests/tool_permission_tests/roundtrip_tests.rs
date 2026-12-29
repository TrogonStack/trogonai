use super::*;
use anyhow::anyhow;
use sha2::{Digest as _, Sha256};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};
use trogon_team_rpc::{ExactToolExecutionOwner, ToolExecutionScope, TrustedToolCall, consume_one_use_tool_permission};

use trogon_team_nats::{
    ProvisionedToolOperation, SessionToolGrantPublisher, SessionToolGrantReceipt, ToolOperationInventory,
    TrustedSessionToolGrant,
};

use trogonai_proto::peers::v1alpha1 as peer;
use trogonai_proto::teams::{
    ConsumeSessionToolPermissionRequest, DecideSessionToolPermissionRequest, DecideSessionToolPermissionResponse,
    GetSessionToolPermissionRequest, GetSessionToolPermissionResponse, RequestSessionToolPermissionRequest,
    RequestSessionToolPermissionResponse, SessionToolPermission,
};

const TOOL_CALL: &str = "tool-call-shell-1";
const OPERATION_NAME: &str = "shell";

fn now_ms() -> Result<u64> {
    Ok(u64::try_from(
        SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
    )?)
}

fn digest_hex(label: &str) -> String {
    hex::encode(Sha256::digest(label.as_bytes()))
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

struct ReservedHandoff {
    id: String,
    owner: TrustedPeerOwner,
    peer_id: Option<String>,
    connector_id: Option<String>,
    generation: Option<u64>,
    operation: ProvisionedToolOperation,
    operation_id: String,
}

async fn reserve_and_provision(
    broker: &Broker,
    setup: &Setup,
    host: &Host,
    key: &str,
) -> Result<(ReservedHandoff, ExactToolExecutionOwner)> {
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
    let connector_id = reference.connector_id.as_deref().ok_or_else(|| anyhow!("connector"))?;
    let generation = reference.generation.ok_or_else(|| anyhow!("generation"))?;
    let attachment_id = ProvisionedToolOperation::attachment_pin(connector_id, generation, attempt, "quinn", 1, 1)?;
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
        peer_id: reference.peer_id.clone().ok_or_else(|| anyhow!("peer"))?,
        connector_id: connector_id.into(),
        generation,
        handoff_id: id.clone(),
        attachment_id,
        reserved_turn: u64::from(attempt),
        tool_call_id: TOOL_CALL.into(),
        operation_name: OPERATION_NAME.into(),
        operation_digest: digest_hex("operation-shell"),
        arguments_digest: digest_hex("arguments-shell"),
        expires_at_ms: now_ms()? + 300_000,
    };
    let operation_id = operation.operation_id()?;
    let inventory = ToolOperationInventory::open(&setup.js).await?;
    assert!(
        ExactToolExecutionOwner::register(
            inventory,
            operation.clone(),
            b"operation-shell".to_vec(),
            b"other".to_vec(),
        )
        .await
        .is_err()
    );
    let inventory = ToolOperationInventory::open(&setup.js).await?;
    assert!(inventory.resolve(&operation_id).await.is_err());
    let executor = ExactToolExecutionOwner::register(
        inventory,
        operation.clone(),
        b"operation-shell".to_vec(),
        b"arguments-shell".to_vec(),
    )
    .await?;
    Ok((
        ReservedHandoff {
            id,
            owner: TrustedPeerOwner::new(PeerTenantId::new("demo")?, CallerId::new("remy")?),
            peer_id: reference.peer_id.clone(),
            connector_id: reference.connector_id.clone(),
            generation: reference.generation,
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
async fn signed_person_approves_once_and_worker_consumes_exactly_once() -> Result<()> {
    let broker = Broker::tool_reviewer().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.tool_permission_host().await?;
    let grants = SessionToolGrantPublisher::open(&setup.js, setup::tenant()).await?;
    let server = host.register(&service).await?;
    let tool_server = host.register_tool_permissions(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    assert_eq!(
        operator.activity(&setup, &host).await?.session_tool_permissions_enabled,
        Some(true)
    );
    let app = operator.router(&setup, &host);

    let (handoff, left_owner) = reserve_and_provision(&broker, &setup, host.as_ref(), "tool-permission-1").await?;
    let exercise = async {
        let worker = broker.tool_client("remy").await?;
        let body = request(&handoff);
        let open = || host.worker_tool_permission(&handoff.owner, "RequestSessionToolPermission", &body);

        // Person routes stay closed until an exact grant exists.
        let pending_probe = worker
            .request_session_tool_permission(&RequestSessionToolPermissionRequest::decode_from_slice(&body)?)
            .await?
            .permission;
        assert_eq!(pending_probe.state.as_deref(), Some("pending"));
        assert_eq!(pending_probe.handoff_id.as_deref(), Some(handoff.id.as_str()));
        assert_eq!(
            pending_probe.operation_id.as_deref(),
            Some(handoff.operation_id.as_str())
        );
        assert_eq!(pending_probe.operation_name.as_deref(), Some(OPERATION_NAME));
        assert!(pending_probe.decision.is_none());
        assert_eq!(
            RequestSessionToolPermissionResponse::decode_from_slice(&open().await?)?.permission,
            pending_probe
        );
        assert!(matches!(
            host.worker_tool_permission(&handoff.owner, "DecideSessionToolPermission", &[])
                .await,
            Err(TeamServiceError::Denied)
        ));
        invoke(
            &app,
            &operator,
            GET,
            &get(&handoff.id, &handoff.operation_id),
            StatusCode::FORBIDDEN,
        )
        .await?;
        invoke(
            &app,
            &operator,
            DECIDE,
            &decide(&pending_probe, "approve_once"),
            StatusCode::FORBIDDEN,
        )
        .await?;

        let receipt = issue_grant(&grants, &handoff.operation, &operator).await?;
        let query = invoke(
            &app,
            &operator,
            GET,
            &get(&handoff.id, &handoff.operation_id),
            StatusCode::OK,
        )
        .await?;
        assert_eq!(
            GetSessionToolPermissionResponse::decode_from_slice(&query)?.permission,
            pending_probe
        );
        let mut forged = decide(&pending_probe, "approve_once");
        forged.request_id = Some("stale".into());
        invoke(&app, &operator, DECIDE, &forged, StatusCode::CONFLICT).await?;
        invoke(
            &app,
            &operator,
            DECIDE,
            &decide(&pending_probe, "allow_always"),
            StatusCode::BAD_REQUEST,
        )
        .await?;

        let decided_bytes = invoke(
            &app,
            &operator,
            DECIDE,
            &decide(&pending_probe, "approve_once"),
            StatusCode::OK,
        )
        .await?;
        let approved = DecideSessionToolPermissionResponse::decode_from_slice(&decided_bytes)?.permission;
        assert_eq!(approved.state.as_deref(), Some("approved"));
        assert_eq!(approved.decision.as_deref(), Some("approve_once"));
        assert_eq!(approved.revision, Some(2));
        assert_eq!(
            invoke(
                &app,
                &operator,
                DECIDE,
                &decide(&pending_probe, "approve_once"),
                StatusCode::OK,
            )
            .await?,
            decided_bytes
        );
        invoke(
            &app,
            &operator,
            DECIDE,
            &decide(&pending_probe, "deny"),
            StatusCode::CONFLICT,
        )
        .await?;

        let consume_body = consume(
            &approved,
            handoff.peer_id.clone(),
            handoff.connector_id.clone(),
            handoff.generation,
        )
        .encode_to_vec();
        let right_owner = ExactToolExecutionOwner::register(
            ToolOperationInventory::open(&setup.js).await?,
            handoff.operation.clone(),
            b"operation-shell".to_vec(),
            b"arguments-shell".to_vec(),
        )
        .await?;
        let proof = peer::AttachmentRef {
            peer_id: handoff.peer_id.clone(),
            connector_id: handoff.connector_id.clone(),
            generation: handoff.generation,
        };
        let call = |args: &[u8]| {
            TrustedToolCall::new(
                handoff.operation_id.clone(),
                handoff.id.clone(),
                OPERATION_NAME.into(),
                b"operation-shell".to_vec(),
                args.to_vec(),
            )
        };
        let calls = AtomicUsize::new(0);
        let execute = |operation: Vec<u8>, arguments: Vec<u8>| {
            let calls = &calls;
            async move {
                assert_eq!(operation, b"operation-shell");
                assert_eq!(arguments, b"arguments-shell");
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        };
        // Wrong local bytes still fail closed even when the live lease holds.
        assert!(
            consume_one_use_tool_permission(
                &worker,
                &ToolExecutionScope {
                    project: setup::project(),
                    team: setup::team(),
                },
                &proof,
                call(b"other")?,
                &left_owner,
                execute,
            )
            .await
            .is_err()
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        let (left, right) = tokio::join!(
            left_owner.execute(&worker, execute),
            right_owner.execute(&worker, execute)
        );
        assert_ne!(left.is_ok(), right.is_ok(), "left {left:?}, right {right:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        // Exactly one successful consume: identical retry must not reissue success.
        assert!(matches!(
            host.worker_tool_permission(&handoff.owner, "ConsumeSessionToolPermission", &consume_body)
                .await,
            Err(TeamServiceError::Conflict)
        ));
        let mut read = GetSessionToolPermissionRequest {
            peer_id: handoff.peer_id.clone(),
            connector_id: handoff.connector_id.clone(),
            generation: handoff.generation,
            ..get(&handoff.id, &handoff.operation_id)
        };
        let observed = GetSessionToolPermissionResponse::decode_from_slice(
            &host
                .worker_tool_permission(&handoff.owner, "GetSessionToolPermission", &read.encode_to_vec())
                .await?,
        )?
        .permission;
        assert_eq!(observed.state.as_deref(), Some("consumed"));
        assert_eq!(observed.request_id, approved.request_id);
        assert_eq!(observed.revision, Some(3));
        read.generation = read.generation.map(|g| g + 1);
        assert!(matches!(
            host.worker_tool_permission(&handoff.owner, "GetSessionToolPermission", &read.encode_to_vec())
                .await,
            Err(TeamServiceError::Denied)
        ));

        // Independent grant remains revocable after decide; person routes fail closed.
        grants.revoke(&receipt).await?;
        invoke(
            &app,
            &operator,
            GET,
            &get(&handoff.id, &handoff.operation_id),
            StatusCode::FORBIDDEN,
        )
        .await?;
        invoke(
            &app,
            &operator,
            DECIDE,
            &decide(&pending_probe, "approve_once"),
            StatusCode::FORBIDDEN,
        )
        .await?;

        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        result=exercise=>result?,
        lost=maintain_attachment(&broker,&handoff)=>lost?,
    }
    tool_server.stop().await.map_err(|_| anyhow!("stop tool permissions"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}

#[tokio::test]
async fn revoked_operation_inventory_blocks_owner_dispatch_before_consume() -> Result<()> {
    let broker = Broker::tool_reviewer().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.tool_permission_host().await?;
    let grants = SessionToolGrantPublisher::open(&setup.js, setup::tenant()).await?;
    let server = host.register(&service).await?;
    let tool_server = host.register_tool_permissions(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    assert_eq!(
        operator.activity(&setup, &host).await?.session_tool_permissions_enabled,
        Some(true)
    );
    let app = operator.router(&setup, &host);

    let (handoff, owner) =
        reserve_and_provision(&broker, &setup, host.as_ref(), "tool-permission-owner-revoke-1").await?;
    let exercise = async {
        let pending = RequestSessionToolPermissionResponse::decode_from_slice(
            &host
                .worker_tool_permission(&handoff.owner, "RequestSessionToolPermission", &request(&handoff))
                .await?,
        )?
        .permission;
        assert_eq!(pending.state.as_deref(), Some("pending"));
        let _receipt = issue_grant(&grants, &handoff.operation, &operator).await?;
        let approved = DecideSessionToolPermissionResponse::decode_from_slice(
            &invoke(
                &app,
                &operator,
                DECIDE,
                &decide(&pending, "approve_once"),
                StatusCode::OK,
            )
            .await?,
        )?
        .permission;
        assert_eq!(approved.state.as_deref(), Some("approved"));

        let inventory = ToolOperationInventory::open(&setup.js).await?;
        let (_, revision) = inventory.resolve(&handoff.operation_id).await?;
        inventory.revoke(&handoff.operation, revision).await?;

        let worker = broker.tool_client("remy").await?;
        let calls = AtomicUsize::new(0);
        let execute = |operation: Vec<u8>, arguments: Vec<u8>| {
            let calls = &calls;
            async move {
                assert_eq!(operation, b"operation-shell");
                assert_eq!(arguments, b"arguments-shell");
                calls.fetch_add(1, Ordering::SeqCst);
                Ok(())
            }
        };
        assert!(owner.execute(&worker, execute).await.is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        result=exercise=>result?,
        lost=maintain_attachment(&broker,&handoff)=>lost?,
    }
    tool_server.stop().await.map_err(|_| anyhow!("stop tool permissions"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}

#[tokio::test]
async fn revoked_person_grant_prevents_worker_consume_of_an_approval() -> Result<()> {
    let broker = Broker::tool_reviewer().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.tool_permission_host().await?;
    let grants = SessionToolGrantPublisher::open(&setup.js, setup::tenant()).await?;
    let server = host.register(&service).await?;
    let tool_server = host.register_tool_permissions(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    assert_eq!(
        operator.activity(&setup, &host).await?.session_tool_permissions_enabled,
        Some(true)
    );
    let app = operator.router(&setup, &host);

    let (handoff, _executor) =
        reserve_and_provision(&broker, &setup, host.as_ref(), "tool-permission-revoke-1").await?;
    let exercise = async {
        let pending = RequestSessionToolPermissionResponse::decode_from_slice(
            &host
                .worker_tool_permission(&handoff.owner, "RequestSessionToolPermission", &request(&handoff))
                .await?,
        )?
        .permission;
        assert_eq!(pending.state.as_deref(), Some("pending"));
        let receipt = issue_grant(&grants, &handoff.operation, &operator).await?;
        let approved = DecideSessionToolPermissionResponse::decode_from_slice(
            &invoke(
                &app,
                &operator,
                DECIDE,
                &decide(&pending, "approve_once"),
                StatusCode::OK,
            )
            .await?,
        )?
        .permission;
        assert_eq!(approved.state.as_deref(), Some("approved"));

        // Host revoke before Decider consume must deny execution authority.
        grants.revoke(&receipt).await?;
        let consume_body = consume(
            &approved,
            handoff.peer_id.clone(),
            handoff.connector_id.clone(),
            handoff.generation,
        )
        .encode_to_vec();
        assert!(matches!(
            host.worker_tool_permission(&handoff.owner, "ConsumeSessionToolPermission", &consume_body)
                .await,
            Err(TeamServiceError::Denied)
        ));
        // The worker cannot recover a revoked decision through a status lookup.
        let read = GetSessionToolPermissionRequest {
            peer_id: handoff.peer_id.clone(),
            connector_id: handoff.connector_id.clone(),
            generation: handoff.generation,
            ..get(&handoff.id, &handoff.operation_id)
        };
        assert!(matches!(
            host.worker_tool_permission(&handoff.owner, "GetSessionToolPermission", &read.encode_to_vec())
                .await,
            Err(TeamServiceError::Denied)
        ));
        let cancel = WithdrawSessionToolPermissionRequest {
            handoff_id: approved.handoff_id.clone(),
            operation_id: approved.operation_id.clone(),
            request_id: approved.request_id.clone(),
            expected_revision: approved.revision,
            peer_id: handoff.peer_id.clone(),
            connector_id: handoff.connector_id.clone(),
            generation: handoff.generation,
        };
        let worker = broker.tool_client("remy").await?;
        let closed = worker.withdraw_session_tool_permission(&cancel).await?.permission;
        assert_eq!(closed.state.as_deref(), Some("withdrawn"));
        assert_eq!(
            worker.withdraw_session_tool_permission(&cancel).await?.permission,
            closed
        );
        assert!(matches!(
            host.worker_tool_permission(&handoff.owner, "ConsumeSessionToolPermission", &consume_body)
                .await,
            Err(TeamServiceError::Conflict)
        ));

        Ok::<(), anyhow::Error>(())
    };
    tokio::select! {
        result=exercise=>result?,
        lost=maintain_attachment(&broker,&handoff)=>lost?,
    }
    tool_server.stop().await.map_err(|_| anyhow!("stop tool permissions"))?;
    server.stop().await.map_err(|_| anyhow!("stop peer"))?;
    Ok(())
}
