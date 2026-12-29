use super::*;
use anyhow::anyhow;
use std::sync::atomic::{AtomicUsize, Ordering};
use trogon_team_nats::{SessionToolGrantPublisher, ToolOperationInventory};
use trogon_team_rpc::{ExactToolExecutionOwner, ToolExecutionScope, TrustedToolCall, consume_one_use_tool_permission};
use trogon_team_service::TeamServiceError;
use trogonai_proto::peers::v1alpha1 as peer;
use trogonai_proto::teams::{
    DecideSessionToolPermissionResponse, GetSessionToolPermissionRequest, GetSessionToolPermissionResponse,
    RequestSessionToolPermissionRequest, RequestSessionToolPermissionResponse, WithdrawSessionToolPermissionRequest,
};

const TOOL_CALL: &str = "tool-call-shell-1";
const OPERATION_NAME: &str = "shell";
const OPERATION_BYTES: &[u8] = b"operation-shell";
const ARGUMENT_BYTES: &[u8] = b"arguments-shell";

async fn reserve_and_provision(
    broker: &Broker,
    setup: &Setup,
    host: &Host,
    key: &str,
) -> Result<(ReservedHandoff, ExactToolExecutionOwner)> {
    let turn = reserve_turn(broker, host, key).await?;
    provision_owner(
        setup,
        &turn,
        TOOL_CALL,
        OPERATION_NAME,
        OPERATION_BYTES.to_vec(),
        ARGUMENT_BYTES.to_vec(),
    )
    .await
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
            OPERATION_BYTES.to_vec(),
            ARGUMENT_BYTES.to_vec(),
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
                OPERATION_BYTES.to_vec(),
                args.to_vec(),
            )
        };
        let calls = AtomicUsize::new(0);
        let execute = |operation: Vec<u8>, arguments: Vec<u8>| {
            let calls = &calls;
            async move {
                assert_eq!(operation, OPERATION_BYTES);
                assert_eq!(arguments, ARGUMENT_BYTES);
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
                assert_eq!(operation, OPERATION_BYTES);
                assert_eq!(arguments, ARGUMENT_BYTES);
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
