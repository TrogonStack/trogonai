use super::super::{denied, receive};
use super::*;
use crate::console::constants::{GET_ROUTES, SET_ROUTES};

fn change(revision: u64, request_id: &str, lead: Option<&str>) -> SetDirectRoutesRequest {
    SetDirectRoutesRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        expected_revision: Some(revision),
        request_id: Some(request_id.into()),
        mode: Some(if lead.is_some() { "supervisor" } else { "mesh" }.into()),
        supervisor_agent_id: lead.map(|name| AgentId { value: name.into() }).into(),
    }
}

async fn call(
    operator: &Operator,
    setup: &Setup,
    host: &Arc<Host>,
    command: Option<SetDirectRoutesRequest>,
    status: StatusCode,
) -> Result<Vec<u8>> {
    let request = match command {
        Some(change) => operator.post(SET_ROUTES, change.encode_to_vec())?,
        None => operator.post(
            GET_ROUTES,
            GetDirectRoutesRequest {
                project_id: setup::project().into(),
                team_id: setup::team().into(),
            }
            .encode_to_vec(),
        )?,
    };
    let response = operator.router(setup, host).oneshot(request).await?;
    assert_eq!(response.status(), status);
    if status == StatusCode::OK {
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    }
    Ok(to_bytes(response.into_body(), 65536).await?.to_vec())
}

pub(super) async fn enable_supervisor(operator: &Operator, setup: &Setup, host: &Arc<Host>) -> Result<()> {
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let command = change(1, "route-quinn", Some("quinn"));
    let data = call(operator, setup, host, Some(command), StatusCode::OK).await?;
    let updated = SetDirectRoutesResponse::decode_from_slice(&data)?;
    assert_eq!(updated.revision, Some(2));
    assert_eq!(updated.mode.as_deref(), Some("supervisor"));
    assert_eq!(updated.supervisor_agent_id.value, "quinn");
    Ok(())
}

#[tokio::test]
async fn signed_routes_require_admin_current_membership_and_matching_revision() -> Result<()> {
    let broker = Broker::start().await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    let host = setup.host().await?;
    let operator = Operator::new().await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Member.as_str().into())
        .await?;
    call(&operator, &setup, &host, None, StatusCode::FORBIDDEN).await?;
    call(
        &operator,
        &setup,
        &host,
        Some(change(1, "forbidden", Some("quinn"))),
        StatusCode::FORBIDDEN,
    )
    .await?;
    setup
        .roles
        .put(&operator.key, ProjectRole::Administrator.as_str().into())
        .await?;
    let initial = call(&operator, &setup, &host, None, StatusCode::OK).await?;
    let mesh = GetDirectRoutesResponse::decode_from_slice(&initial)?;
    assert_eq!(mesh.revision, Some(1));
    assert_eq!(mesh.mode.as_deref(), Some("mesh"));
    assert!(!mesh.supervisor_agent_id.is_set());
    let mut inconsistent = change(1, "inconsistent", Some("quinn"));
    inconsistent.mode = Some("mesh".into());
    for bad in [
        inconsistent,
        change(1, "non-member", Some("unknown")),
        change(0, "zero", None),
        change(1, " ", None),
    ] {
        call(&operator, &setup, &host, Some(bad), StatusCode::BAD_REQUEST).await?;
    }
    enable_supervisor(&operator, &setup, &host).await?;
    enable_supervisor(&operator, &setup, &host).await?;
    for bad in [change(1, "stale", None), change(2, "route-quinn", None)] {
        call(&operator, &setup, &host, Some(bad), StatusCode::CONFLICT).await?;
    }
    let replacement = setup.host().await?;
    let data = call(&operator, &setup, &replacement, None, StatusCode::OK).await?;
    let policy = GetDirectRoutesResponse::decode_from_slice(&data)?;
    assert_eq!(policy.revision, Some(2));
    assert_eq!(policy.supervisor_agent_id.value, "quinn");
    setup.remove_remy().await?;
    call(
        &operator,
        &setup,
        &replacement,
        Some(change(2, "removed", Some("remy"))),
        StatusCode::BAD_REQUEST,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn route_change_blocks_cached_batches_status_replies_and_new_intake_until_restored() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let quinn = broker.rpc("quinn").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let from = remy.enroll(&enrollment("remy", "one")).await?;
    let to = sage.enroll(&enrollment("sage", "one")).await?;
    let first = assignment(&from, &to, "cached");
    let accepted = remy.send(&first).await?;
    let id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("message ID"))?;
    host.reconcile(0).await?;
    let batch = receive(&sage, &to).await?;
    let later = remy.send(&assignment(&from, &to, "pending")).await?;
    enable_supervisor(&operator, &setup, &host).await?;
    host.reconcile(0).await?;
    let activity = operator.activity(&setup, &host).await?;
    assert!(
        activity
            .entries
            .iter()
            .any(|entry| entry.handoff_id == later.message.message_id && entry.status.as_deref() == Some("accepted"))
    );
    let roster = remy
        .roster(&peer::RosterRequest {
            attachment_ref: from.attachment.attachment_ref.clone(),
            ..Default::default()
        })
        .await?;
    assert!(roster.peers.iter().any(|peer| peer.peer_id == lead.peer_id));
    assert!(roster.peers.iter().all(|peer| peer.peer_id != to.peer_id));
    assert!(remy.send(&first).await.is_err_and(denied));
    assert!(
        remy.status(&peer::StatusRequest {
            attachment_ref: from.attachment.attachment_ref.clone(),
            idempotency_key: first.idempotency_key
        })
        .await
        .is_err_and(denied)
    );
    let mut reply = assignment(&to, &from, &format!("managed-reply-{id}"));
    reply.reply_to_message_id = Some(id.to_owned());
    assert!(
        sage.status(&peer::StatusRequest {
            attachment_ref: to.attachment.attachment_ref.clone(),
            idempotency_key: reply.idempotency_key.clone()
        })
        .await
        .is_err_and(denied)
    );
    assert!(sage.send(&reply).await.is_err_and(denied));
    assert!(
        sage.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: to.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );
    let data = call(
        &operator,
        &setup,
        &host,
        Some(change(2, "restore", None)),
        StatusCode::OK,
    )
    .await?;
    assert_eq!(SetDirectRoutesResponse::decode_from_slice(&data)?.revision, Some(3));
    let replay = receive(&sage, &to).await?;
    assert_eq!(replay.batch, batch.batch);
    sage.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: to.attachment.attachment_ref.clone(),
        batch_id: replay.batch.batch_id.clone(),
    })
    .await?;
    host.reconcile(1).await?;
    assert_eq!(receive(&sage, &to).await?.messages[0].metadata, later.message);
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn administrator_can_cancel_a_queued_lateral_message_after_narrowing_routes() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let quinn = broker.rpc("quinn").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let sender = remy.enroll(&enrollment("remy", "one")).await?;
    let recipient = sage.enroll(&enrollment("sage", "one")).await?;
    let old = remy.send(&assignment(&sender, &recipient, "queued")).await?;
    host.reconcile(0).await?;
    enable_supervisor(&operator, &setup, &host).await?;
    let next = quinn.send(&assignment(&lead, &recipient, "from-lead")).await?;
    host.reconcile(1).await?;
    assert!(
        sage.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: recipient.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );
    let command = ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: old.message.message_id.clone(),
        expected_revision: Some(1),
        action: Some("cancel".into()),
        reason: Some("Route no longer allowed".into()),
        request_id: Some("cancel-lateral".into()),
    };
    let result = operator
        .router(&setup, &host)
        .oneshot(operator.post(CONTROL, command.encode_to_vec())?)
        .await?;
    assert_eq!(result.status(), StatusCode::OK);
    host.reconcile(2).await?;
    let batch = receive(&sage, &recipient).await?;
    assert_eq!(batch.messages.len(), 1);
    assert_eq!(batch.messages[0].metadata, next.message);
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
