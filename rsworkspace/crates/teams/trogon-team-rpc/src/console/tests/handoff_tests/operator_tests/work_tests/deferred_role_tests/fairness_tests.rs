use super::*;

#[tokio::test]
async fn terminal_pending_role_histories_do_not_delay_a_fresh_handoff_over_tls() -> Result<()> {
    const TERMINAL_KEYS: usize = 32;

    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let renew = peer::HeartbeatRequest {
        attachment_ref: lead.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_ON_USER_PROMPT.into()),
        ..Default::default()
    };

    for index in 0..TERMINAL_KEYS {
        if index % 16 == 0 {
            quinn.heartbeat(&renew).await?;
        }
        let key = format!("terminal-{index:02}");
        let receipt = quinn.send(&deferred_role_send(&lead, &key, 2)).await?;
        assert_deferred(&receipt);
    }

    quinn.heartbeat(&renew).await?;
    tokio::time::sleep(Duration::from_secs(3)).await;
    // Two batches expire the requests. Two more replay both batches as closed.
    for round in 0..4 {
        host.reconcile(round).await?;
    }
    quinn.heartbeat(&renew).await?;

    // Index 30 of 33 falls outside both a wrapped cursor's first 16 keys and
    // the round-based window starting at index 31. Only one key needs work.
    let live = deferred_role_send(&lead, "terminal-29-live", 60);
    let pending = quinn.send(&live).await?;
    assert_deferred(&pending);

    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    host.reconcile(4).await?;

    let accepted = quinn.send(&live).await?;
    assert!(
        accepted.message.is_set(),
        "a warmed host must accept the live key on the next reconciliation without replaying terminal history"
    );
    assert!(accepted.queued_until_ms.is_none());
    assert_eq!(quinn.send(&live).await?, accepted);
    assert_eq!(accepted.message.recipient_peer_id, reviewer.peer_id);

    let message_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing accepted message id"))?;
    // Delivery sees the newly committed outbox on the next directory read.
    host.reconcile(5).await?;
    let delivered = receive(&remy, &reviewer).await?;
    assert_eq!(delivered.batch.message_ids, [message_id]);
    assert_eq!(delivered.messages.len(), 1);
    assert_eq!(delivered.messages[0].text.as_deref(), Some(PRIVATE));

    let remy_id = reviewer
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing remy peer"))?;
    let remy_peer = trogon_peer::PeerId::parse(&remy_id)?;
    let store = setup.peer_store().await?;
    assert_eq!(store.history(&remy_peer).await?.state().inbox.len(), 1);
    drop(store);

    peers
        .stop()
        .await
        .map_err(|_| anyhow::anyhow!("stop peers before restart"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;

    // Cold hints after restart: replay remains authoritative and must not
    // create a second delivery for the already accepted live key.
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    for round in 0..3 {
        host.reconcile(round).await?;
    }
    assert_eq!(quinn.send(&live).await?, accepted);

    let store = setup.peer_store().await?;
    assert_eq!(store.history(&remy_peer).await?.state().inbox.len(), 1);
    drop(store);
    let replay = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert_eq!(replay.batch.message_ids, [message_id]);
    assert_eq!(replay.messages.len(), 1);

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn unreadable_history_reports_failure_without_starving_another_request() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let damaged = deferred_role_send(&lead, "a-damaged", 60);
    let healthy = deferred_role_send(&lead, "b-healthy", 60);
    assert_deferred(&quinn.send(&damaged).await?);
    assert_deferred(&quinn.send(&healthy).await?);

    // Append invalid bytes only to the first request in this isolated broker.
    let stream = setup
        .js
        .get_stream(format!("PENDING_ROLE_{}", hex::encode(setup::tenant().value)))
        .await?;
    let subject = stream.get_raw_message(1).await?.subject;
    setup.js.publish(subject, "invalid event".into()).await?.await?;

    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    assert!(host.reconcile(0).await.is_err());
    assert!(matches!(
        quinn.send(&damaged).await,
        Err(trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)))
            if fault.code().code() == trogonai_proto::google::rpc::Code::UNAVAILABLE
    ));
    let accepted = quinn.send(&healthy).await?;
    assert!(accepted.message.is_set());
    assert_eq!(accepted.message.recipient_peer_id, reviewer.peer_id);

    // A failed read stays eligible for retry and cannot suppress delivery.
    assert!(host.reconcile(1).await.is_err());
    let delivered = receive(&remy, &reviewer).await?;
    assert_eq!(delivered.batch.message_ids.len(), 1);
    assert_eq!(
        delivered.batch.message_ids.first(),
        accepted.message.message_id.as_ref()
    );
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
