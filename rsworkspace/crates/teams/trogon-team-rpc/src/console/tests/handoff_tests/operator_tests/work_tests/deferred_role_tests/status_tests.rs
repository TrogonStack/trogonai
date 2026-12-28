use super::*;

fn missing(error: trogon_peer_nats::PeerRpcClientError) -> bool {
    matches!(
        error,
        trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if fault.code().code() == trogonai_proto::google::rpc::Code::FAILED_PRECONDITION
    )
}

fn status_key(attachment: &peer::EnrollResponse, key: &str) -> peer::StatusRequest {
    peer::StatusRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        idempotency_key: Some(key.into()),
    }
}

fn assert_queued_receipt(status: &peer::StatusResponse, queued_until_ms: Option<u64>) {
    assert_eq!(
        status.status.and_then(|value| value.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_UNRESOLVED)
    );
    assert_eq!(status.queued_until_ms, queued_until_ms);
    assert_eq!((status.reserved_turns, status.turn_limit), (None, None));
    assert!(!status.message.is_set());
    assert!(!status.request_batch.is_set());
    assert!(status.observed_at.is_set());
}

fn assert_expired_receipt(status: &peer::StatusResponse, queued_until_ms: Option<u64>) {
    assert_eq!(
        status.status.and_then(|value| value.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_EXPIRED)
    );
    assert_eq!(status.queued_until_ms, queued_until_ms);
    assert_eq!((status.reserved_turns, status.turn_limit), (None, None));
    assert!(!status.message.is_set());
    assert!(!status.request_batch.is_set());
    assert!(status.observed_at.is_set());
}

#[tokio::test]
async fn deferred_sender_status_is_read_only_survives_restart_and_denies_foreign_lookups_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let original_peer_id = lead.peer_id.clone();
    let lead_id = trogon_peer::PeerId::parse(original_peer_id.as_deref().ok_or_else(|| anyhow::anyhow!("lead"))?)?;

    assert!(
        quinn
            .status(&status_key(&lead, "never-queued"))
            .await
            .is_err_and(missing)
    );

    let request = deferred_role_send(&lead, "status-queued-1", 60);
    let deferred = quinn.send(&request).await?;
    assert_deferred(&deferred);
    let store = setup.peer_store().await?;
    let before = store.history(&lead_id).await?.state().clone();
    drop(store);
    assert!(before.outbox.is_empty());

    let first = quinn.status(&status_key(&lead, "status-queued-1")).await?;
    assert_queued_receipt(&first, deferred.queued_until_ms);
    let second = quinn.status(&status_key(&lead, "status-queued-1")).await?;
    assert_queued_receipt(&second, deferred.queued_until_ms);

    let store = setup.peer_store().await?;
    let after = store.history(&lead_id).await?.state().clone();
    drop(store);
    assert!(after == before);
    assert_eq!(quinn.send(&request).await?, deferred);
    let idle = operator.activity(&setup, &host).await?;
    assert!(idle.entries.is_empty());

    assert!(
        remy.status(&status_key(&reviewer, "status-queued-1"))
            .await
            .is_err_and(missing)
    );
    assert!(
        remy.status(&status_key(&lead, "status-queued-1"))
            .await
            .is_err_and(denied)
    );
    assert!(
        quinn
            .status(&status_key(&reviewer, "status-queued-1"))
            .await
            .is_err_and(denied)
    );

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop original host"))?;
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;

    let resumed = quinn.status(&status_key(&lead, "status-queued-1")).await?;
    assert_queued_receipt(&resumed, deferred.queued_until_ms);
    assert_eq!(quinn.send(&request).await?, deferred);

    let stale = lead.attachment.attachment_ref.clone();
    quinn
        .detach(&peer::DetachRequest {
            attachment_ref: stale.clone(),
        })
        .await?;
    assert!(
        quinn
            .status(&peer::StatusRequest {
                attachment_ref: stale.clone(),
                idempotency_key: Some("status-queued-1".into()),
            })
            .await
            .is_err_and(missing)
    );

    let lead = quinn.enroll(&enrollment("quinn", "two")).await?;
    assert_eq!(lead.peer_id, original_peer_id);
    assert!(
        quinn
            .status(&peer::StatusRequest {
                attachment_ref: stale,
                idempotency_key: Some("status-queued-1".into()),
            })
            .await
            .is_err_and(missing)
    );
    let reattached = quinn.status(&status_key(&lead, "status-queued-1")).await?;
    assert_queued_receipt(&reattached, deferred.queued_until_ms);

    let mut resumed_send = request.clone();
    resumed_send.attachment_ref = lead.attachment.attachment_ref.clone();
    assert_eq!(quinn.send(&resumed_send).await?, deferred);

    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    host.reconcile(0).await?;
    let accepted = quinn.send(&resumed_send).await?;
    assert!(accepted.message.is_set());
    assert!(accepted.queued_until_ms.is_none());

    let accepted_status = quinn.status(&status_key(&lead, "status-queued-1")).await?;
    assert!(accepted_status.message.is_set());
    assert_eq!(accepted_status.message, accepted.message);
    assert!(accepted_status.queued_until_ms.is_none());
    assert!(accepted_status.observed_at.is_set());
    assert!(
        accepted_status
            .status
            .and_then(|value| value.as_known())
            .is_some_and(|status| {
                matches!(
                    status,
                    peer::MessageStatus::MESSAGE_STATUS_ACCEPTED | peer::MessageStatus::MESSAGE_STATUS_INTAKE_RECORDED
                )
            })
    );
    assert!(
        remy.status(&status_key(&reviewer, "status-queued-1"))
            .await
            .is_err_and(missing)
    );
    assert!(
        quinn
            .status(&status_key(&lead, "never-queued"))
            .await
            .is_err_and(missing)
    );

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn deferred_sender_status_reports_expired_queue_without_accepting_over_tls() -> Result<()> {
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
    let lead_id = trogon_peer::PeerId::parse(lead.peer_id.as_deref().ok_or_else(|| anyhow::anyhow!("lead"))?)?;

    let short = deferred_role_send(&lead, "status-expire-1", 2);
    let deferred = quinn.send(&short).await?;
    assert_deferred(&deferred);
    let pending = quinn.status(&status_key(&lead, "status-expire-1")).await?;
    assert_queued_receipt(&pending, deferred.queued_until_ms);

    tokio::time::sleep(Duration::from_secs(3)).await;
    // Only a durable expiry can close a pending receipt, even after its deadline.
    let undecided = quinn.status(&status_key(&lead, "status-expire-1")).await?;
    assert_queued_receipt(&undecided, deferred.queued_until_ms);
    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    host.reconcile(0).await?;

    let expired = quinn.status(&status_key(&lead, "status-expire-1")).await?;
    assert_expired_receipt(&expired, deferred.queued_until_ms);
    let again = quinn.status(&status_key(&lead, "status-expire-1")).await?;
    assert_expired_receipt(&again, deferred.queued_until_ms);

    let store = setup.peer_store().await?;
    assert!(store.history(&lead_id).await?.state().outbox.is_empty());
    drop(store);
    let remy_empty = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
        })
        .await?;
    assert!(!remy_empty.batch.is_set());
    assert!(remy_empty.messages.is_empty());
    assert!(
        remy.status(&status_key(&reviewer, "status-expire-1"))
            .await
            .is_err_and(missing)
    );

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
