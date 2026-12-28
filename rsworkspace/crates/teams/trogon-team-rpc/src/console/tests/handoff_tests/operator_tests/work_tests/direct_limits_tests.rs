use super::super::super::{denied, receive};
use super::delegation_tests::{exhausted, settle_outbox};
use super::role_send_tests::{ready_role, role_send};
use super::*;
use trogon_peer_nats::PeerRpcClientError;
use trogon_team_nats::WorkCeilings;
use trogonai_proto::google::rpc::Code;

fn conflict(error: PeerRpcClientError) -> bool {
    matches!(
        error,
        PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.code().code() == Code::FAILED_PRECONDITION
    )
}

fn ceilings() -> WorkCeilings {
    WorkCeilings {
        team_units: 10,
        team_claims: 3,
        cumulative_units: 100,
        delegations_per_agent: 1,
    }
}

fn expires_at_ms(ttl_ms: i64) -> Result<u64> {
    Ok(u64::try_from(chrono::Utc::now().timestamp_millis() + ttl_ms)?)
}

async fn assert_direct(app: &Router, operator: &Operator, agent: &str, count: u64, maximum: u64) -> Result<()> {
    let read = read_role_grant(app, operator, agent).await?;
    assert_eq!(read.work_usage.outstanding_direct_messages, Some(count));
    assert_eq!(read.work_usage.direct_message_limit, Some(maximum));
    Ok(())
}

#[tokio::test]
async fn named_direct_limit_spans_sessions_restart_and_settlement_over_tls() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", "quinn"), ("sage", "quinn"), ("remy", "remy")],
    )
    .await?;
    let limits = setup.provision_work_limits().await?;
    let deadline = expires_at_ms(600_000)?;
    let original = limits.publish("checkout", ceilings(), deadline, 0).await?;
    let host = setup.direct_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let other = broker.rpc("sage").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let twin = other.enroll(&enrollment("sage", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    assert_ne!(lead.peer_id, twin.peer_id);

    setup.set_role_grant("quinn", "lead", &[], 3, 300_000).await?;
    setup.grant("remy").await?;
    let app = operator.router(&setup, &host);
    let legacy = read_role_grant(&app, &operator, "quinn").await?;
    assert!(legacy.work_usage.is_set());
    assert_eq!(legacy.work_usage.direct_message_limit, None);
    assert_eq!(legacy.work_usage.outstanding_direct_messages, None);

    let left = assignment(&lead, &reviewer, "direct-cap-1");
    let right = assignment(&twin, &reviewer, "direct-cap-2");
    assert!(quinn.send(&left).await.is_err_and(denied));
    limits
        .publish_with_direct_limit("checkout", ceilings(), 1, deadline, original)
        .await?;
    let (a, b) = tokio::join!(quinn.send(&left), other.send(&right));
    let (winner, loser, accepted, won, pending, winner_from, loser_from) = match (a, b) {
        (Ok(a), Err(e)) => {
            assert!(exhausted(e));
            (&quinn, &other, a, left, right, &lead, &twin)
        }
        (Err(e), Ok(b)) => {
            assert!(exhausted(e));
            (&other, &quinn, b, right, left, &twin, &lead)
        }
        _ => anyhow::bail!("only one of two quinn Sessions fits the unsettled direct limit"),
    };
    assert_eq!(winner.send(&won).await?, accepted);

    let mut changed = won.clone();
    changed.text = Some("Different direct body".into());
    assert!(winner.send(&changed).await.is_err_and(conflict));
    assert!(loser.send(&pending).await.is_err_and(exhausted));
    assert!(
        winner
            .send(&assignment(winner_from, &reviewer, "direct-cap-3"))
            .await
            .is_err_and(exhausted)
    );

    assert_direct(&app, &operator, "quinn", 1, 1).await?;
    assert_direct(&app, &operator, "remy", 0, 1).await?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop original host"))?;
    drop(app);
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.direct_host().await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;

    assert_eq!(winner.send(&won).await?, accepted);
    assert!(loser.send(&pending).await.is_err_and(exhausted));

    let app = operator.router(&setup, &host);
    assert_direct(&app, &operator, "quinn", 1, 1).await?;
    // Renew the recipient independently of the time spent migrating the host.
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let sender = winner_from
        .peer_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing winner peer"))?;
    settle_outbox(&setup, &host, &remy, &reviewer, sender).await?;

    assert_direct(&app, &operator, "quinn", 0, 1).await?;
    let released = loser.send(&pending).await?;
    assert!(released.message.is_set());
    assert_eq!(loser.send(&pending).await?, released);
    assert_ne!(released.message.message_id, accepted.message.message_id);
    assert!(
        winner
            .send(&assignment(winner_from, &reviewer, "direct-cap-3"))
            .await
            .is_err_and(exhausted)
    );

    let released_sender = loser_from
        .peer_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing released peer"))?;
    settle_outbox(&setup, &host, &remy, &reviewer, released_sender).await?;

    assert_direct(&app, &operator, "quinn", 0, 1).await?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn direct_freeze_and_policy_loss_preserve_prepared_reply_and_exact_retries_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let limits = setup.provision_work_limits().await?;
    let revision = limits
        .publish_with_direct_limit("checkout", ceilings(), 1, expires_at_ms(600_000)?, 0)
        .await?;
    let host = setup.direct_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);
    setup.set_role_grant("quinn", "lead", &[], 3, 300_000).await?;
    setup.grant("remy").await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let prepared_send = assignment(&lead, &reviewer, "direct-prepared-1");
    let prepared_accepted = quinn.send(&prepared_send).await?;
    assert_eq!(quinn.send(&prepared_send).await?, prepared_accepted);
    let prepared_id = prepared_accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing prepared message id"))?;
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [prepared_id.as_str()]);

    limits
        .publish_with_direct_limit("checkout", ceilings(), 0, expires_at_ms(600_000)?, revision)
        .await?;
    assert!(
        quinn
            .send(&assignment(&lead, &reviewer, "direct-frozen-2"))
            .await
            .is_err_and(exhausted)
    );
    assert_eq!(quinn.send(&prepared_send).await?, prepared_accepted);

    let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{prepared_id}"));
    reply.reply_to_message_id = Some(prepared_id.clone());
    reply.text = Some("Canonical managed reply under zero".into());
    let answered = remy.send(&reply).await?;
    assert_eq!(remy.send(&reply).await?, answered);

    let mut mismatched = reply.clone();
    mismatched.reply_to_message_id = Some("not-the-parent".into());
    assert!(remy.send(&mismatched).await.is_err_and(denied));
    let mut forged_key = assignment(&reviewer, &lead, "forged-reply");
    forged_key.reply_to_message_id = Some(prepared_id);
    forged_key.text = Some("Forged noncanonical reply".into());
    assert!(remy.send(&forged_key).await.is_err_and(exhausted));

    assert_direct(&app, &operator, "remy", 0, 0).await?;
    assert_direct(&app, &operator, "quinn", 1, 0).await?;

    setup.js.delete_key_value("TEAM_WORK_LIMITS").await?;
    assert!(
        quinn
            .send(&assignment(&lead, &reviewer, "direct-missing-1"))
            .await
            .is_err_and(|error| matches!(error, PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)) if fault.code().code() == Code::UNAVAILABLE))
    );
    assert_eq!(quinn.send(&prepared_send).await?, prepared_accepted);
    assert_eq!(remy.send(&reply).await?, answered);

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn direct_freeze_leaves_role_allowance_independent_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let limits = setup.provision_work_limits().await?;
    let deadline = expires_at_ms(600_000)?;
    let revision = limits
        .publish_with_direct_limit("checkout", ceilings(), 0, deadline, 0)
        .await?;
    let host = setup.direct_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);
    setup.set_role_grant("quinn", "lead", &[], 3, 300_000).await?;
    setup.grant("remy").await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    let direct = assignment(&lead, &reviewer, "ordinary");
    assert!(quinn.send(&direct).await.is_err_and(exhausted));
    assert!(
        quinn
            .send(&role_send(&lead, "independent-role"))
            .await?
            .message
            .is_set()
    );
    assert_direct(&app, &operator, "quinn", 0, 0).await?;
    let grant = read_role_grant(&app, &operator, "quinn").await?;
    assert_eq!(grant.work_usage.outstanding_delegations, Some(1));
    limits
        .publish_with_direct_limit("checkout", ceilings(), 1, deadline, revision)
        .await?;
    assert!(quinn.send(&direct).await?.message.is_set());
    assert_direct(&app, &operator, "quinn", 1, 1).await?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
