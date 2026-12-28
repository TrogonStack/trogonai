use super::super::super::{denied, receive};
use super::claimed_fixture::PRIVATE;
use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

fn no_worker(error: trogon_peer_nats::PeerRpcClientError) -> bool {
    matches!(error, trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
        if fault.code().code() == trogonai_proto::google::rpc::Code::NOT_FOUND)
}

fn without_private(body: &[u8]) {
    assert!(!String::from_utf8_lossy(body).contains(PRIVATE));
}

fn role_target() -> peer::PrivateRoleTarget {
    peer::PrivateRoleTarget {
        role_id: Some("reviewer".into()),
        budget: Some(3),
        required_capabilities: vec!["verify".into()],
    }
}

fn role_send(from: &peer::EnrollResponse, key: &str) -> peer::SendRequest {
    peer::SendRequest {
        attachment_ref: from.attachment.attachment_ref.clone(),
        recipient_peer_id: None,
        idempotency_key: Some(key.into()),
        text: Some(PRIVATE.into()),
        private_role: role_target().into(),
        ..Default::default()
    }
}

fn ready_role(attachment: &peer::EnrollResponse, role: &str, budget: u64) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_READY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: Some(role.into()),
        private_max_budget: Some(budget),
        ..Default::default()
    }
}

fn busy_role(attachment: &peer::EnrollResponse) -> peer::HeartbeatRequest {
    peer::HeartbeatRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        availability: Some(peer::PeerAvailability::PEER_AVAILABILITY_BUSY.into()),
        delivery_capability: Some(peer::DeliveryCapability::DELIVERY_CAPABILITY_PRIVATE_ROLE_WORKER.into()),
        private_role_id: None,
        private_max_budget: None,
        ..Default::default()
    }
}

#[tokio::test]
async fn private_role_targeting_retries_and_isolates_inboxes_over_tls() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    setup.grant("remy").await?;
    setup.set_grant("sage", &["author"], 3, 300_000).await?;

    let first = role_send(&lead, "role-target-1");
    assert!(quinn.send(&first).await.is_err_and(no_worker));

    remy.heartbeat(&ready_role(&reviewer, "author", 3)).await?;
    assert!(quinn.send(&first).await.is_err_and(no_worker));

    remy.heartbeat(&ready_role(&reviewer, "reviewer", 2)).await?;
    assert!(quinn.send(&first).await.is_err_and(no_worker));

    // Remy's low budget stays advertised and is ignored once Sage qualifies.
    sage.heartbeat(&ready_role(&helper, "reviewer", 3)).await?;
    assert!(quinn.send(&first).await.is_err_and(no_worker));
    setup.grant("sage").await?;
    let accepted = quinn.send(&first).await?;
    assert_eq!(quinn.send(&first).await?, accepted);
    assert_eq!(accepted.message.recipient_peer_id, helper.peer_id);

    // The first sender append is enough to exclude this worker before intake.
    assert!(quinn.send(&role_send(&lead, "pending")).await.is_err_and(no_worker));
    let sage_id = helper
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing sage peer"))?;
    let remy_id = reviewer
        .peer_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing remy peer"))?;

    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    sage.heartbeat(&busy_role(&helper)).await?;
    assert_eq!(quinn.send(&first).await?, accepted);
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop original host"))?;
    drop(host);
    service.drain().await?;
    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&replacement).await?;
    setup.js.query_account().await?;
    assert_eq!(quinn.send(&first).await?, accepted);
    assert_eq!(accepted.message.recipient_peer_id.as_deref(), Some(sage_id.as_str()));

    let mut changed = first.clone();
    changed.private_role = peer::PrivateRoleTarget {
        role_id: Some("reviewer".into()),
        budget: Some(4),
        required_capabilities: vec!["verify".into()],
    }
    .into();
    assert!(quinn.send(&changed).await.is_err_and(|err| matches!(err, trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)) if fault.status().code == 10)));

    let mut dual = first.clone();
    dual.recipient_peer_id = Some(remy_id.clone());
    assert!(quinn.send(&dual).await.is_err_and(|err| matches!(err, trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault)) if fault.status().code == 3)));

    let second = role_send(&lead, "role-target-2");
    let redirected = quinn.send(&second).await?;
    assert_eq!(quinn.send(&second).await?, redirected);
    assert_eq!(redirected.message.recipient_peer_id.as_deref(), Some(remy_id.as_str()));
    assert_ne!(redirected.message.recipient_peer_id, accepted.message.recipient_peer_id);

    host.reconcile(0).await?;
    host.reconcile(1).await?;

    let first_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing first message id"))?;
    let second_id = redirected
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing second message id"))?;

    let sage_batch = receive(&sage, &helper).await?;
    assert_eq!(sage_batch.batch.message_ids, [first_id]);
    assert_eq!(sage_batch.messages.len(), 1);
    assert!(sage_batch.messages[0].text.as_deref() == Some(PRIVATE));

    let remy_batch = receive(&remy, &reviewer).await?;
    assert_eq!(remy_batch.batch.message_ids, [second_id]);
    assert_eq!(remy_batch.messages.len(), 1);
    assert!(remy_batch.messages[0].text.as_deref() == Some(PRIVATE));

    assert!(
        remy.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: helper.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
        })
        .await
        .is_err_and(denied)
    );
    assert!(
        sage.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
        })
        .await
        .is_err_and(denied)
    );

    let lead_id = trogon_peer::PeerId::parse(lead.peer_id.as_deref().ok_or_else(|| anyhow::anyhow!("lead"))?)?;
    let sage_peer = trogon_peer::PeerId::parse(&sage_id)?;
    let remy_peer = trogon_peer::PeerId::parse(&remy_id)?;
    let store = setup.peer_store().await?;
    let sender = store.history(&lead_id).await?;
    let sage_history = store.history(&sage_peer).await?;
    let remy_history = store.history(&remy_peer).await?;
    drop(store);
    assert_eq!(sender.state().outbox.len(), 2);
    assert_eq!(sage_history.state().inbox.len(), 1);
    assert_eq!(
        sage_history.state().inbox[0].message.message_id.as_deref(),
        Some(first_id)
    );
    assert_eq!(remy_history.state().inbox.len(), 1);
    assert_eq!(
        remy_history.state().inbox[0].message.message_id.as_deref(),
        Some(second_id)
    );

    let activity = operator.activity(&setup, &host).await?;
    without_private(&activity.encode_to_vec());
    assert_eq!(activity.entries.len(), 2);
    for entry in &activity.entries {
        let terms = entry
            .requested_work
            .as_option()
            .ok_or_else(|| anyhow::anyhow!("missing role selector"))?;
        assert_eq!(terms.role_id.as_deref(), Some("reviewer"));
        assert_eq!(terms.budget, Some(3));
        assert_eq!(terms.required_capabilities, ["verify"]);
    }
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(first_id)
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("sage")
    }));
    assert!(activity.entries.iter().any(|entry| {
        entry.handoff_id.as_deref() == Some(second_id)
            && entry.sender_agent_id.as_deref() == Some("quinn")
            && entry.recipient_agent_id.as_deref() == Some("remy")
    }));

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn supervised_reports_cannot_race_an_unsettled_private_role_worker_over_tls() -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_sage(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    enable_supervisor(&operator, &setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    setup.grant("quinn").await?;
    quinn.heartbeat(&ready_role(&lead, "reviewer", 3)).await?;

    assert!(
        remy.send(&assignment(&reviewer, &helper, "lateral-remy-sage"))
            .await
            .is_err_and(denied)
    );
    assert!(
        sage.send(&assignment(&helper, &reviewer, "lateral-sage-remy"))
            .await
            .is_err_and(denied)
    );

    let first = role_send(&reviewer, "supervised-role-1");
    let accepted = remy.send(&first).await?;
    assert_eq!(remy.send(&first).await?, accepted);
    assert_eq!(accepted.message.recipient_peer_id, lead.peer_id);

    // Remy's unsettled outbox must exclude Quinn before intake, even when Sage's
    // route-filtered Directory cannot see Remy.
    let second = role_send(&helper, "supervised-role-2");
    assert!(sage.send(&second).await.is_err_and(no_worker));

    let remy_id = trogon_peer::PeerId::parse(
        reviewer
            .peer_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing remy peer"))?,
    )?;
    let sage_id = trogon_peer::PeerId::parse(
        helper
            .peer_id
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("missing sage peer"))?,
    )?;
    let store = setup.peer_store().await?;
    let remy_history = store.history(&remy_id).await?;
    let sage_history = store.history(&sage_id).await?;
    drop(store);
    assert_eq!(remy_history.state().outbox.len(), 1);
    assert!(!remy_history.state().outbox[0].settlement.is_set());
    assert!(sage_history.state().outbox.is_empty());

    assert_eq!(remy.send(&first).await?, accepted);

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
