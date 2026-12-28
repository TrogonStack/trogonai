use super::super::super::{denied, receive};
use super::claimed_fixture::PRIVATE;
use super::*;
use trogonai_proto::peers::v1alpha1 as peer;

pub(super) fn no_worker(error: trogon_peer_nats::PeerRpcClientError) -> bool {
    matches!(error, trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
        if fault.code().code() == trogonai_proto::google::rpc::Code::NOT_FOUND)
}

fn invalid(error: trogon_peer_nats::PeerRpcClientError) -> bool {
    matches!(error, trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
        if fault.code().code() == trogonai_proto::google::rpc::Code::INVALID_ARGUMENT)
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

pub(super) fn role_send(from: &peer::EnrollResponse, key: &str) -> peer::SendRequest {
    peer::SendRequest {
        attachment_ref: from.attachment.attachment_ref.clone(),
        recipient_peer_id: None,
        idempotency_key: Some(key.into()),
        text: Some(PRIVATE.into()),
        private_role: role_target().into(),
        ..Default::default()
    }
}

pub(super) fn ready_role(attachment: &peer::EnrollResponse, role: &str, budget: u64) -> peer::HeartbeatRequest {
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
            reserve_turn_for: None,
        })
        .await
        .is_err_and(denied)
    );
    assert!(
        sage.prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: reviewer.attachment.attachment_ref.clone(),
            prompt_id: None,
            expected_request_id: None,
            reserve_turn_for: None,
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

#[tokio::test]
async fn cycle_review_role_keys_exclude_the_implementer_over_tls() -> Result<()> {
    check_review_author("sage").await
}

#[tokio::test]
async fn cycle_review_excludes_other_sessions_of_the_implementing_agent() -> Result<()> {
    check_review_author("remy").await
}

async fn check_review_author(other_agent: &str) -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", "quinn"), ("remy", "remy"), ("sage", other_agent)],
    )
    .await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let implementer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    setup.grant("remy").await?;

    let request = assignment(&lead, &implementer, "cycle-implement-1");
    let accepted = quinn.send(&request).await?;
    assert_eq!(quinn.send(&request).await?, accepted);
    host.reconcile(0).await?;
    let prepared = receive(&remy, &implementer).await?;
    let request_id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing implementation request id"))?
        .to_owned();
    assert_eq!(prepared.batch.message_ids, [request_id.as_str()]);

    let mut reply = assignment(&implementer, &lead, &format!("managed-reply-{request_id}"));
    reply.reply_to_message_id = Some(request_id.clone());
    reply.text = Some(PRIVATE.into());
    let answered = remy.send(&reply).await?;
    assert_eq!(remy.send(&reply).await?, answered);
    let reply_id = answered
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing implementation reply id"))?
        .to_owned();
    assert_ne!(reply_id, request_id);
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: implementer.attachment.attachment_ref.clone(),
        batch_id: prepared.batch.batch_id.clone(),
    })
    .await?;
    host.reconcile(1).await?;

    let lead_batch = receive(&quinn, &lead).await?;
    assert_eq!(lead_batch.batch.message_ids, [reply_id.as_str()]);
    assert_eq!(lead_batch.messages.len(), 1);
    assert_eq!(lead_batch.messages[0].text.as_deref(), Some(PRIVATE));

    remy.heartbeat(&ready_role(&implementer, "reviewer", 3)).await?;
    let review = role_send(&lead, &format!("cycle-review-{reply_id}"));
    assert!(quinn.send(&review).await.is_err_and(no_worker));

    assert!(
        quinn
            .send(&role_send(&lead, "cycle-review-missing"))
            .await
            .is_err_and(invalid)
    );
    assert!(
        quinn
            .send(&role_send(&lead, &format!("cycle-review-{request_id}")))
            .await
            .is_err_and(invalid)
    );
    let mut queued = review.clone();
    queued.queue_for_seconds = Some(30);
    assert!(quinn.send(&queued).await.is_err_and(invalid));

    if other_agent == "remy" {
        remy.heartbeat(&busy_role(&implementer)).await?;
        sage.heartbeat(&ready_role(&helper, "reviewer", 3)).await?;
        assert!(quinn.send(&review).await.is_err_and(no_worker));
        // This Session is eligible for an ordinary assignment under the same grant.
        let ordinary = quinn.send(&role_send(&lead, "ordinary-role")).await?;
        assert_eq!(ordinary.message.recipient_peer_id, helper.peer_id);
        peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
        return Ok(());
    }
    setup.grant("sage").await?;
    sage.heartbeat(&ready_role(&helper, "reviewer", 3)).await?;
    let reviewed = quinn.send(&review).await?;
    assert_eq!(quinn.send(&review).await?, reviewed);
    assert_eq!(reviewed.message.recipient_peer_id, helper.peer_id);
    assert!(quinn.send(&queued).await.is_err_and(invalid));

    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn turn_retry_for_a_private_role_requires_detach_even_after_lease_expiry() -> Result<()> {
    use super::handoff_limits_tests::reserve;

    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = Arc::into_inner(setup.work_host().await?).ok_or_else(|| anyhow::anyhow!("host shared"))?;
    let host = Arc::new(host.with_turn_retry_approval());
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    let sent = quinn.send(&role_send(&lead, "uncertain-review")).await?;
    let id = sent
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing assignment"))?;
    host.reconcile(0).await?;
    let _ = receive(&remy, &reviewer).await?;
    // Discard the successful receipt before dispatch and abandon the lease.
    drop(remy.prepare_batch(&reserve(&reviewer, id)).await?);
    drop(remy);
    let before = operator.activity(&setup, &host).await?;
    let until = before
        .agents
        .iter()
        .find(|a| a.agent_id.as_deref() == Some("remy"))
        .and_then(|a| a.expires_at_ms)
        .ok_or_else(|| anyhow::anyhow!("missing lease"))?;
    let remaining = (until - chrono::Utc::now().timestamp_millis()).max(0);
    assert!(remaining <= 10_000);
    tokio::time::sleep(Duration::from_millis(u64::try_from(remaining)? + 10)).await;
    let expired = operator.activity(&setup, &host).await?;
    assert_eq!(expired.entries[0].status.as_deref(), Some("turn_reserved"));
    let approval = ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(id.into()),
        expected_revision: Some(1),
        request_id: Some("approve-private-retry".into()),
        action: Some("approve_turn_2".into()),
        reason: Some("Confirmed no invocation".into()),
    };
    let app = operator.router(&setup, &host);
    let approve = async || -> Result<StatusCode> {
        Ok(app
            .clone()
            .oneshot(operator.post(CONTROL, approval.encode_to_vec())?)
            .await?
            .status())
    };
    assert_eq!(approve().await?, StatusCode::CONFLICT);
    let remy = broker.rpc("remy").await?;
    let next = remy.enroll(&enrollment("remy", "two")).await?;
    assert_ne!(
        next.attachment.attachment_ref.generation,
        reviewer.attachment.attachment_ref.generation
    );
    assert!(remy.prepare_batch(&reserve(&next, id)).await.is_err_and(denied));
    remy.detach(&peer::DetachRequest {
        attachment_ref: next.attachment.attachment_ref.clone(),
    })
    .await?;
    assert_eq!(approve().await?, StatusCode::OK);
    let current = remy.enroll(&enrollment("remy", "three")).await?;
    let request = reserve(&current, id);
    let (a, b) = tokio::join!(remy.prepare_batch(&request), remy.prepare_batch(&request));
    match (a, b) {
        (Ok(won), Err(lost)) | (Err(lost), Ok(won)) => {
            assert_eq!(won.reserved_turn_attempt, Some(2));
            assert!(denied(lost));
        }
        _ => anyhow::bail!("expected one private retry"),
    }
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
