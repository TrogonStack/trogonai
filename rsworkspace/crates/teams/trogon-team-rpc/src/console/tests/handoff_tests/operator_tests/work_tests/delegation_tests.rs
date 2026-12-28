use super::super::super::receive;
use super::role_send_tests::{ready_role, role_send};
use super::*;
use crate::handoff::Host;
use std::time::Duration;
use trogon_peer_nats::PeerRpcClientError;
use trogonai_proto::google::rpc::Code;
use trogonai_proto::peers::v1alpha1 as peer;

pub(super) fn exhausted(error: PeerRpcClientError) -> bool {
    matches!(
        error,
        PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.code().code() == Code::RESOURCE_EXHAUSTED
    )
}

fn queued_role(from: &peer::EnrollResponse, key: &str, seconds: u32) -> peer::SendRequest {
    let mut request = role_send(from, key);
    request.queue_for_seconds = Some(seconds);
    request
}

fn assert_deferred(receipt: &peer::SendResponse) {
    assert!(!receipt.message.is_set());
    let now = u64::try_from(chrono::Utc::now().timestamp_millis()).unwrap_or_default();
    assert!(receipt.queued_until_ms.is_some_and(|until| until > now));
}

pub(super) async fn settle_outbox(
    setup: &Setup,
    host: &Host,
    remy: &trogon_peer_nats::PeerRpcClient,
    reviewer: &peer::EnrollResponse,
    sender_peer: &str,
) -> Result<()> {
    host.reconcile(0).await?;
    let prepared = receive(remy, reviewer).await?;
    let expected = prepared
        .batch
        .message_ids
        .first()
        .ok_or_else(|| anyhow::anyhow!("missing prepared message"))?;
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
        batch_id: prepared.batch.batch_id.clone(),
    })
    .await?;
    host.reconcile(1).await?;
    let peer_id = trogon_peer::PeerId::parse(sender_peer)?;
    let store = setup.peer_store().await?;
    tokio::time::timeout(Duration::from_secs(10), async {
        let mut ticks = tokio::time::interval(Duration::from_millis(100));
        loop {
            ticks.tick().await;
            host.reconcile(2).await?;
            let history = store.history(&peer_id).await?;
            if history
                .state()
                .outbox
                .iter()
                .any(|entry| entry.message.message_id.as_ref() == Some(expected) && entry.settlement.is_set())
            {
                return Ok::<_, anyhow::Error>(());
            }
        }
    })
    .await??;
    Ok(())
}

async fn assert_delegations(app: &Router, operator: &Operator, agent: &str, count: u64) -> Result<()> {
    let read = read_role_grant(app, operator, agent).await?;
    assert_eq!(read.reserved_claim_budget, Some(0));
    assert_eq!(read.work_usage.outstanding_delegations, Some(count));
    assert_eq!(read.work_usage.delegation_limit, Some(1));
    Ok(())
}

#[tokio::test]
async fn per_sender_agent_delegation_cap_spans_sessions_restart_and_settlement_over_tls() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", "quinn"), ("sage", "quinn"), ("remy", "remy")],
    )
    .await?;
    let host = super::limited_delegation_host(&setup, 1).await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);

    let quinn = broker.rpc("quinn").await?;
    let other = broker.rpc("sage").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let twin = other.enroll(&enrollment("sage", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    assert_ne!(lead.peer_id, twin.peer_id);
    setup.set_role_grant("quinn", "lead", &[], 3, 300_000).await?;
    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;

    let first = role_send(&lead, "delegation-cap-1");
    let accepted = quinn.send(&first).await?;
    assert!(accepted.message.is_set());
    assert_eq!(quinn.send(&first).await?, accepted);
    assert_delegations(&app, &operator, "quinn", 1).await?;
    assert_delegations(&app, &operator, "remy", 0).await?;

    let blocked = role_send(&twin, "delegation-cap-2");
    assert!(other.send(&blocked).await.is_err_and(exhausted));
    assert!(
        other
            .send(&queued_role(&twin, "delegation-cap-queue", 30))
            .await
            .is_err_and(exhausted)
    );
    assert!(
        quinn
            .send(&role_send(&lead, "delegation-cap-3"))
            .await
            .is_err_and(exhausted)
    );
    assert!(
        quinn
            .send(&queued_role(&lead, "delegation-cap-4", 30))
            .await
            .is_err_and(exhausted)
    );
    assert_eq!(quinn.send(&first).await?, accepted);

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop original host"))?;
    drop(app);
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = super::limited_delegation_host(&setup, 1).await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;

    assert_eq!(quinn.send(&first).await?, accepted);
    assert!(other.send(&blocked).await.is_err_and(exhausted));
    assert!(
        other
            .send(&queued_role(&twin, "delegation-cap-queue", 30))
            .await
            .is_err_and(exhausted)
    );
    assert_delegations(&app, &operator, "quinn", 1).await?;

    let sender = lead
        .peer_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing lead peer"))?;
    settle_outbox(&setup, &host, &remy, &reviewer, sender).await?;
    assert_delegations(&app, &operator, "quinn", 0).await?;

    let released = other.send(&blocked).await?;
    assert!(released.message.is_set());
    assert_eq!(other.send(&blocked).await?, released);
    assert_ne!(released.message.message_id, accepted.message.message_id);
    assert_delegations(&app, &operator, "quinn", 1).await?;
    assert!(
        quinn
            .send(&role_send(&lead, "delegation-cap-3"))
            .await
            .is_err_and(exhausted)
    );

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn queued_pending_role_occupies_sender_delegation_cap_until_expiry_over_tls() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", "quinn"), ("sage", "quinn"), ("remy", "remy")],
    )
    .await?;
    let host = super::limited_delegation_host(&setup, 1).await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);

    let quinn = broker.rpc("quinn").await?;
    let other = broker.rpc("sage").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let twin = other.enroll(&enrollment("sage", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    assert_ne!(lead.peer_id, twin.peer_id);
    setup.set_role_grant("quinn", "lead", &[], 3, 300_000).await?;

    let pending = queued_role(&lead, "delegation-pending-1", 60);
    let deferred = quinn.send(&pending).await?;
    assert_deferred(&deferred);
    assert_eq!(quinn.send(&pending).await?, deferred);
    assert_delegations(&app, &operator, "quinn", 1).await?;

    assert!(
        other
            .send(&role_send(&twin, "delegation-pending-2"))
            .await
            .is_err_and(exhausted)
    );
    assert!(
        other
            .send(&queued_role(&twin, "delegation-pending-3", 30))
            .await
            .is_err_and(exhausted)
    );
    assert!(
        quinn
            .send(&role_send(&lead, "delegation-pending-4"))
            .await
            .is_err_and(exhausted)
    );
    assert_eq!(quinn.send(&pending).await?, deferred);

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop original host"))?;
    drop(app);
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = super::limited_delegation_host(&setup, 1).await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);

    assert_eq!(quinn.send(&pending).await?, deferred);
    assert!(
        other
            .send(&role_send(&twin, "delegation-pending-2"))
            .await
            .is_err_and(exhausted)
    );
    assert_delegations(&app, &operator, "quinn", 1).await?;

    // Advance only the queue Decider clock, keeping the live Session leases intact.
    let queue = setup.pending_roles().await?;
    let keys = queue.pending_for_agent("shop", "checkout", "quinn", 8).await?;
    let [key] = keys.as_slice() else {
        anyhow::bail!("expected one pending request")
    };
    let view = queue
        .get(key)
        .await?
        .ok_or_else(|| anyhow::anyhow!("missing pending request"))?;
    queue.expire(key, view.revision, view.request.expires_at_ms).await?;
    host.reconcile(0).await?;
    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    assert_delegations(&app, &operator, "quinn", 0).await?;

    let freed = other.send(&role_send(&twin, "delegation-pending-2")).await?;
    assert!(freed.message.is_set());
    assert_eq!(other.send(&role_send(&twin, "delegation-pending-2")).await?, freed);
    assert_delegations(&app, &operator, "quinn", 1).await?;
    assert!(
        quinn
            .send(&role_send(&lead, "delegation-pending-4"))
            .await
            .is_err_and(exhausted)
    );
    assert!(quinn.send(&pending).await.is_err_and(|error| matches!(
        error,
        PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.code().code() == Code::FAILED_PRECONDITION
    )));

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
