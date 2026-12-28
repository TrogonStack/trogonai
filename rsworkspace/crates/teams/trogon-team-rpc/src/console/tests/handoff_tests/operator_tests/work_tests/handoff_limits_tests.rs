use super::super::super::receive;
use super::delegation_tests::exhausted;
use super::*;
use trogon_peer_nats::PeerRpcClientError;
use trogon_team_nats::WorkCeilings;
use trogonai_proto::google::rpc::Code;
use trogonai_proto::peers::v1alpha1 as peer;

pub(super) fn ceilings() -> WorkCeilings {
    WorkCeilings {
        team_units: 10,
        team_claims: 3,
        cumulative_units: 100,
        delegations_per_agent: 1,
    }
}

pub(super) fn expires_at_ms(ttl_ms: i64) -> Result<u64> {
    Ok(u64::try_from(chrono::Utc::now().timestamp_millis() + ttl_ms)?)
}

pub(super) fn reserve(attachment: &peer::EnrollResponse, handoff_id: &str) -> peer::PrepareBatchRequest {
    peer::PrepareBatchRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        reserve_turn_for: Some(handoff_id.into()),
        ..Default::default()
    }
}

pub(super) async fn assert_handoffs(
    app: &Router,
    operator: &Operator,
    agent: &str,
    count: u64,
    maximum: u64,
) -> Result<()> {
    let read = read_role_grant(app, operator, agent).await?;
    assert_eq!(read.work_usage.active_handoffs, Some(count));
    assert_eq!(read.work_usage.active_handoff_limit, Some(maximum));
    Ok(())
}

pub(super) async fn renew_session(
    client: &trogon_peer_nats::PeerRpcClient,
    name: &str,
) -> Result<peer::EnrollResponse> {
    // Re-enrolling a live connector returns its current generation without
    // extending the ten-second lease. Renew it before racing for capacity.
    let session = client.enroll(&enrollment(name, "one")).await?;
    client
        .heartbeat(&peer::HeartbeatRequest {
            attachment_ref: session.attachment.attachment_ref.clone(),
            availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
            delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_AUTONOMOUS_IDLE_WAKE.into()),
            ..Default::default()
        })
        .await?;
    Ok(session)
}

async fn handoff_only(setup: &Setup) -> Result<Arc<Host>> {
    let host = Arc::into_inner(super::team_limits_tests::limited_work_host(setup).await?)
        .ok_or_else(|| anyhow::anyhow!("work host still shared"))?
        .with_handoff_limits()?;
    Ok(Arc::new(host))
}

#[tokio::test]
async fn active_handoff_limit_spans_sessions_restart_and_acknowledgment_over_tls() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", "quinn"), ("remy", "remy"), ("sage", "remy")],
    )
    .await?;
    let limits = setup.provision_work_limits().await?;
    let deadline = expires_at_ms(600_000)?;
    limits
        .publish_with_handoff_limit("checkout", ceilings(), 10, 1, deadline, 0)
        .await?;
    let host = handoff_only(&setup).await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let other = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let left = remy.enroll(&enrollment("remy", "one")).await?;
    let right = other.enroll(&enrollment("sage", "one")).await?;
    assert_ne!(left.peer_id, right.peer_id);

    setup.grant("remy").await?;
    let app = operator.router(&setup, &host);
    let initial = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(initial.work_usage.active_handoffs, Some(0));
    assert_eq!(initial.work_usage.active_handoff_limit, Some(1));
    assert_eq!(initial.work_usage.outstanding_direct_messages, None);
    assert_eq!(initial.work_usage.direct_message_limit, None);

    let accepted_left = quinn.send(&assignment(&lead, &left, "handoff-cap-1")).await?;
    let accepted_right = quinn.send(&assignment(&lead, &right, "handoff-cap-2")).await?;
    let left_id = accepted_left
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing left handoff"))?;
    let right_id = accepted_right
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing right handoff"))?;
    host.reconcile(0).await?;

    let prepared_left = receive(&remy, &left).await?;
    let prepared_right = receive(&other, &right).await?;
    assert_eq!(prepared_left.batch.message_ids, [left_id.as_str()]);
    assert_eq!(prepared_right.batch.message_ids, [right_id.as_str()]);

    let left = renew_session(&remy, "remy").await?;
    let right = renew_session(&other, "sage").await?;
    let left_request = reserve(&left, &left_id);
    let right_request = reserve(&right, &right_id);
    let (a, b) = tokio::join!(remy.prepare_batch(&left_request), other.prepare_batch(&right_request));
    let (winner, loser, won_id, pending_id, won_batch, winner_peer, loser_peer) = match (a, b) {
        (Ok(a), Err(e)) => {
            assert!(exhausted(e));
            assert_eq!(a.reserved_turn_attempt, Some(1));
            (&remy, &other, left_id, right_id, prepared_left, &left, &right)
        }
        (Err(e), Ok(b)) => {
            assert!(exhausted(e));
            assert_eq!(b.reserved_turn_attempt, Some(1));
            (&other, &remy, right_id, left_id, prepared_right, &right, &left)
        }
        _ => anyhow::bail!("only one of two remy Sessions fits the active handoff limit"),
    };

    // Same pending message retries spend the per-message attempt budget without a second slot.
    assert_eq!(
        winner
            .prepare_batch(&reserve(winner_peer, &won_id))
            .await?
            .reserved_turn_attempt,
        Some(2)
    );
    assert!(
        loser
            .prepare_batch(&reserve(loser_peer, &pending_id))
            .await
            .is_err_and(exhausted)
    );
    assert_handoffs(&app, &operator, "remy", 1, 1).await?;

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop original host"))?;
    drop(app);
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = handoff_only(&setup).await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;

    let left = renew_session(&remy, "remy").await?;
    let right = renew_session(&other, "sage").await?;
    let (winner_peer, loser_peer) = if winner_peer.peer_id == left.peer_id {
        (&left, &right)
    } else {
        (&right, &left)
    };
    assert_eq!(
        winner
            .prepare_batch(&reserve(winner_peer, &won_id))
            .await?
            .reserved_turn_attempt,
        Some(3)
    );
    assert!(
        loser
            .prepare_batch(&reserve(loser_peer, &pending_id))
            .await
            .is_err_and(exhausted)
    );

    let app = operator.router(&setup, &host);
    assert_handoffs(&app, &operator, "remy", 1, 1).await?;

    winner
        .acknowledge_batch(&peer::AcknowledgeBatchRequest {
            attachment_ref: winner_peer.attachment.attachment_ref.clone(),
            batch_id: won_batch.batch.batch_id.clone(),
        })
        .await?;
    host.reconcile(1).await?;
    assert_handoffs(&app, &operator, "remy", 0, 1).await?;

    let released = loser.prepare_batch(&reserve(loser_peer, &pending_id)).await?;
    assert_eq!(released.reserved_turn_attempt, Some(1));
    assert_handoffs(&app, &operator, "remy", 1, 1).await?;

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn active_handoff_freeze_blocks_new_attempts_without_spending_the_retry_budget() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let limits = setup.provision_work_limits().await?;
    let deadline = expires_at_ms(600_000)?;
    let legacy = limits
        .publish_with_direct_limit("checkout", ceilings(), 10, deadline, 0)
        .await?;
    let host = setup.handoff_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    setup.grant("remy").await?;
    setup.set_role_grant("quinn", "lead", &[], 3, 300_000).await?;
    let app = operator.router(&setup, &host);
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let sent = quinn.send(&assignment(&lead, &reviewer, "handoff-freeze")).await?;
    let id = sent
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing handoff"))?;
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [id]);
    let request = reserve(&reviewer, id);
    assert!(remy.prepare_batch(&request).await.is_err_and(denied));
    let first = limits
        .publish_with_handoff_limit("checkout", ceilings(), 10, 0, deadline, legacy)
        .await?;
    assert!(remy.prepare_batch(&request).await.is_err_and(exhausted));
    assert_handoffs(&app, &operator, "remy", 0, 0).await?;
    let open = limits
        .publish_with_handoff_limit("checkout", ceilings(), 10, 1, deadline, first)
        .await?;
    assert_eq!(remy.prepare_batch(&request).await?.reserved_turn_attempt, Some(1));
    let frozen = limits
        .publish_with_handoff_limit("checkout", ceilings(), 10, 0, deadline, open)
        .await?;
    let Err(error) = trogon_team_rpc::reserve_managed_turn(&remy, &reviewer.attachment.attachment_ref, id).await else {
        anyhow::bail!("frozen retry spent an attempt");
    };
    assert_eq!(error.to_string(), "active handoff capacity reached");
    assert_handoffs(&app, &operator, "remy", 1, 0).await?;
    let lead = renew_session(&quinn, "quinn").await?;
    quinn.send(&assignment(&lead, &reviewer, "direct-while-frozen")).await?;
    let sender = read_role_grant(&app, &operator, "quinn").await?;
    assert_eq!(sender.work_usage.active_handoffs, Some(0));
    assert_eq!(sender.work_usage.active_handoff_limit, Some(0));
    assert_eq!(sender.work_usage.outstanding_direct_messages, Some(2));
    assert_eq!(sender.work_usage.direct_message_limit, Some(10));
    limits
        .publish_with_handoff_limit("checkout", ceilings(), 10, 1, deadline, frozen)
        .await?;
    let reviewer = renew_session(&remy, "remy").await?;
    let request = reserve(&reviewer, id);
    assert_eq!(remy.prepare_batch(&request).await?.reserved_turn_attempt, Some(2));
    setup.js.delete_key_value("TEAM_WORK_LIMITS").await?;
    assert!(remy.prepare_batch(&request).await.is_err_and(|error| matches!(
        error, PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.code().code() == Code::UNAVAILABLE
    )));
    let activity = setup.activity(&host).await?;
    let original = activity
        .entries
        .iter()
        .find(|entry| entry.handoff_id.as_deref() == Some(id));
    assert_eq!(original.and_then(|entry| entry.reserved_turns), Some(2));
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
