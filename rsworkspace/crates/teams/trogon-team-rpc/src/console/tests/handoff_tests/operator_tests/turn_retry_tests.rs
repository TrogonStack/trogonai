use super::super::{denied, receive};
use super::*;
use std::sync::Arc;
use trogonai_proto::peers::v1alpha1 as peer;

fn reserve(attachment: &peer::EnrollResponse, handoff_id: &str) -> peer::PrepareBatchRequest {
    peer::PrepareBatchRequest {
        attachment_ref: attachment.attachment.attachment_ref.clone(),
        reserve_turn_for: Some(handoff_id.into()),
        ..Default::default()
    }
}

async fn retry_host(setup: &Setup) -> Result<Arc<Host>> {
    let host = Arc::into_inner(setup.host().await?)
        .ok_or_else(|| anyhow::anyhow!("host still shared"))?
        .with_turn_retry_approval();
    Ok(Arc::new(host))
}

fn exactly_one_reservation(
    left: Result<peer::PrepareBatchResponse, trogon_peer_nats::PeerRpcClientError>,
    right: Result<peer::PrepareBatchResponse, trogon_peer_nats::PeerRpcClientError>,
    attempt: u32,
) -> Result<()> {
    match (left, right) {
        (Ok(won), Err(lost)) | (Err(lost), Ok(won)) => {
            assert!(denied(lost));
            assert_eq!(won.reserved_turn_attempt, Some(attempt));
            Ok(())
        }
        _ => anyhow::bail!("duplicate reserve_turn_for must admit exactly one attempt {attempt}"),
    }
}

#[tokio::test]
async fn opted_in_turn_retry_requires_signed_approval_across_detach_restart_and_races() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = retry_host(&setup).await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "turn-retry-1")).await?;
    let handoff_id = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [handoff_id.as_str()]);

    let request = reserve(&reviewer, &handoff_id);
    let (a, b) = tokio::join!(remy.prepare_batch(&request), remy.prepare_batch(&request));
    exactly_one_reservation(a, b, 1)?;
    assert!(remy.prepare_batch(&request).await.is_err_and(denied));

    let reserved = operator.activity(&setup, &host).await?;
    assert_eq!(reserved.entries.len(), 1);
    assert_eq!(reserved.entries[0].handoff_id.as_deref(), Some(handoff_id.as_str()));
    assert_eq!(reserved.entries[0].status.as_deref(), Some("turn_reserved"));
    assert_eq!(reserved.entries[0].reserved_turns, Some(1));
    assert_eq!(reserved.entries[0].turn_limit, Some(3));
    assert_eq!(reserved.entries[0].revision, Some(1));

    let app = operator.router(&setup, &host);
    let reason = "Authorize one more ACP attempt after Session loss";
    let approve_two = ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(handoff_id.clone()),
        expected_revision: Some(1),
        action: Some("approve_turn_2".into()),
        reason: Some(reason.into()),
        request_id: Some("operator-approve-turn-2".into()),
    };
    let approve_three = ControlHandoffRequest {
        action: Some("approve_turn_3".into()),
        request_id: Some("operator-approve-turn-3-early".into()),
        ..approve_two.clone()
    };
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, approve_two.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;
    let ready = operator.activity(&setup, &host).await?;
    assert_eq!(ready.entries[0].status.as_deref(), Some("turn_retry_ready"));
    assert_eq!(ready.entries[0].reserved_turns, Some(1));
    assert_eq!(ready.entries[0].revision, Some(1));
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, approve_three.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    let approve_body = approve_two.encode_to_vec();
    for _ in 0..2 {
        let response = app
            .clone()
            .oneshot(operator.post(CONTROL, approve_body.clone())?)
            .await?;
        assert_eq!(response.status(), StatusCode::OK);
        let updated = ControlHandoffResponse::decode_from_slice(&to_bytes(response.into_body(), 65536).await?)?;
        assert_eq!(updated.entry.status.as_deref(), Some("turn_retry_approved"));
        assert_eq!(updated.entry.revision, Some(2));
        assert_eq!(updated.entry.reserved_turns, Some(1));
        assert_eq!(updated.entry.turn_limit, Some(3));
    }

    drop(app);
    drop(remy);
    drop(quinn);
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = retry_host(&setup).await?;
    let server = host.register(&replacement).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let approved = operator.activity(&setup, &host).await?;
    assert_eq!(approved.entries.len(), 1);
    assert_eq!(approved.entries[0].status.as_deref(), Some("turn_retry_approved"));
    assert_eq!(approved.entries[0].reserved_turns, Some(1));
    assert_eq!(approved.entries[0].turn_limit, Some(3));
    assert_eq!(approved.entries[0].revision, Some(2));

    let app = operator.router(&setup, &host);
    let history = GetHandoffHistoryRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(handoff_id.clone()),
        before_revision: None,
    };
    let history_response = app
        .clone()
        .oneshot(operator.post(HISTORY, history.encode_to_vec())?)
        .await?;
    assert_eq!(history_response.status(), StatusCode::OK);
    let page = GetHandoffHistoryResponse::decode_from_slice(&to_bytes(history_response.into_body(), 65536).await?)?;
    assert_eq!(page.decisions.len(), 1);
    assert_eq!(page.decisions[0].revision, Some(2));
    assert_eq!(page.decisions[0].action.as_deref(), Some("approve_turn_2"));
    assert_eq!(page.decisions[0].reason.as_deref(), Some(reason));
    assert_eq!(
        &membership_key_for(
            "shop",
            page.decisions[0]
                .actor_id
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("missing decision actor"))?
        ),
        &operator.key
    );

    let remy = broker.rpc("remy").await?;
    let reviewer = remy.enroll(&enrollment("remy", "two")).await?;
    assert_eq!(receive(&remy, &reviewer).await?, prepared);
    let request = reserve(&reviewer, &handoff_id);
    let (a, b) = tokio::join!(remy.prepare_batch(&request), remy.prepare_batch(&request));
    exactly_one_reservation(a, b, 2)?;
    assert!(remy.prepare_batch(&request).await.is_err_and(denied));

    let reserved = operator.activity(&setup, &host).await?;
    assert_eq!(reserved.entries[0].status.as_deref(), Some("turn_reserved"));
    assert_eq!(reserved.entries[0].reserved_turns, Some(2));
    assert_eq!(reserved.entries[0].turn_limit, Some(3));
    assert_eq!(reserved.entries[0].revision, Some(2));

    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;
    let ready = operator.activity(&setup, &host).await?;
    assert_eq!(ready.entries[0].status.as_deref(), Some("turn_retry_ready"));
    assert_eq!(ready.entries[0].reserved_turns, Some(2));
    assert_eq!(ready.entries[0].revision, Some(2));

    let approve_three = ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(handoff_id),
        expected_revision: Some(2),
        action: Some("approve_turn_3".into()),
        reason: Some(reason.into()),
        request_id: Some("operator-approve-turn-3".into()),
    };
    let late_two = ControlHandoffRequest {
        action: Some("approve_turn_2".into()),
        request_id: Some("operator-approve-turn-2-late".into()),
        ..approve_three.clone()
    };
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, late_two.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let response = app
        .clone()
        .oneshot(operator.post(CONTROL, approve_three.encode_to_vec())?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);
    let updated = ControlHandoffResponse::decode_from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(updated.entry.status.as_deref(), Some("turn_retry_approved"));
    assert_eq!(updated.entry.revision, Some(3));
    assert_eq!(updated.entry.reserved_turns, Some(2));
    assert_eq!(updated.entry.turn_limit, Some(3));

    let history_response = app.oneshot(operator.post(HISTORY, history.encode_to_vec())?).await?;
    assert_eq!(history_response.status(), StatusCode::OK);
    let page = GetHandoffHistoryResponse::decode_from_slice(&to_bytes(history_response.into_body(), 65536).await?)?;
    assert_eq!(
        page.decisions
            .iter()
            .map(|decision| (decision.revision, decision.action.as_deref()))
            .collect::<Vec<_>>(),
        [(Some(3), Some("approve_turn_3")), (Some(2), Some("approve_turn_2"))]
    );

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}

#[tokio::test]
async fn packaged_worker_waits_for_a_signed_retry_after_an_uncertain_turn() -> Result<()> {
    use super::super::{agent, fail_one_turn};
    use super::packaged_tests::invoke;

    let broker = Broker::start().await?;
    let Some(mut retry) = broker.peer_process("remy")? else {
        return Ok(());
    };
    let task = agent::assignment_text().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = retry_host(&setup).await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let mut send = assignment(&lead, &reviewer, "signed-retry");
    send.text = Some(task.clone());
    let accepted = quinn.send(&send).await?;
    let id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing request"))?;
    host.reconcile(0).await?;
    fail_one_turn(&remy, &reviewer.attachment.attachment_ref, id).await?;
    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;
    let replacement = remy.enroll(&enrollment("remy", "two")).await?;
    let mut calls = 0;
    let blocked = trogon_team_rpc::run_attached(
        &remy,
        &replacement.attachment.attachment_ref,
        std::num::NonZeroU32::MIN,
        async |_, _| {
            calls += 1;
            anyhow::bail!("retry was not authorized")
        },
    );
    let Err(refusal) = timeout(Duration::from_secs(15), blocked).await? else {
        anyhow::bail!("unexpected automatic retry");
    };
    assert_eq!(refusal.to_string(), "managed turn reservation unconfirmed");
    assert_eq!(calls, 0);
    remy.detach(&peer::DetachRequest {
        attachment_ref: replacement.attachment.attachment_ref.clone(),
    })
    .await?;
    drop(remy);
    let activity = operator.activity(&setup, &host).await?;
    let entry = &activity.entries[0];
    assert_eq!(entry.status.as_deref(), Some("turn_retry_ready"));
    assert_eq!(entry.reserved_turns, Some(1));
    let approval = ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(id.into()),
        expected_revision: entry.revision,
        request_id: Some("review-recovery".into()),
        action: Some("approve_turn_2".into()),
        reason: Some("Verified previous call stopped before any external action".into()),
    };
    let app = operator.router(&setup, &host);
    let response = app
        .clone()
        .oneshot(operator.post(CONTROL, approval.encode_to_vec())?)
        .await?;
    assert_eq!(response.status(), StatusCode::OK);

    let reviewed = agent::responder(broker.service().await?, "checkout_reviewer", "session-remy", task).await?;
    retry.args(["run", "--acp-prefix", "checkout_reviewer", "--max-turns", "1"]);
    assert!(invoke(retry, None).await?.is_empty());
    let reply = reviewed.await??;
    host.reconcile(1).await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let delivered = receive(&quinn, &lead).await?;
    assert_eq!(delivered.messages.len(), 1);
    let message = &delivered.messages[0];
    assert_eq!(message.metadata.reply_to_message_id.as_deref(), Some(id));
    anyhow::ensure!(
        message.text.as_deref() == Some(reply.as_str()),
        "reply did not match the authorized turn"
    );
    quinn
        .acknowledge_batch(&peer::AcknowledgeBatchRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
            batch_id: delivered.batch.batch_id.clone(),
        })
        .await?;

    // Lost decision responses can be replayed even after settlement.
    let response = app.oneshot(operator.post(CONTROL, approval.encode_to_vec())?).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let replay = ControlHandoffResponse::decode_from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(replay.entry.revision, Some(2));
    assert_eq!(replay.entry.reserved_turns, Some(2));
    assert_eq!(replay.entry.status.as_deref(), Some("acknowledged"));
    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 2);
    assert!(
        activity
            .entries
            .iter()
            .all(|row| row.status.as_deref() == Some("acknowledged"))
    );
    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}

#[tokio::test]
async fn correlated_reply_retry_stays_independent_of_its_published_parent() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = retry_host(&setup).await?;
    let server = host.register(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let accepted = quinn.send(&assignment(&lead, &reviewer, "reply-retry-1")).await?;
    let handoff_id = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("handoff"))?;
    host.reconcile(0).await?;
    let prepared = receive(&remy, &reviewer).await?;
    assert_eq!(prepared.batch.message_ids, [handoff_id.as_str()]);

    remy.prepare_batch(&reserve(&reviewer, &handoff_id)).await?;
    let mut reply = assignment(&reviewer, &lead, &format!("managed-reply-{handoff_id}"));
    reply.reply_to_message_id = Some(handoff_id.clone());
    reply.text = Some("Correlated review under retry approval".into());
    let answered = remy.send(&reply).await?;
    assert_eq!(remy.send(&reply).await?, answered);
    let reply_id = answered
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("reply"))?;
    assert_ne!(reply_id, handoff_id);
    host.reconcile(1).await?;

    // A published parent cannot spend another attempt after its managed reply commits.
    assert!(
        remy.prepare_batch(&reserve(&reviewer, &handoff_id))
            .await
            .is_err_and(denied)
    );

    remy.detach(&peer::DetachRequest {
        attachment_ref: reviewer.attachment.attachment_ref.clone(),
    })
    .await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let incoming = receive(&quinn, &lead).await?;
    assert_eq!(incoming.batch.message_ids, [reply_id.as_str()]);
    assert_eq!(incoming.messages.len(), 1);
    assert_eq!(
        incoming.messages[0].metadata.reply_to_message_id.as_deref(),
        Some(handoff_id.as_str())
    );
    assert_eq!(
        incoming.messages[0].text.as_deref(),
        Some("Correlated review under retry approval")
    );

    // Discard the successful receipt before any ACP dispatch so the attempt is uncertain.
    drop(quinn.prepare_batch(&reserve(&lead, &reply_id)).await?);
    assert!(quinn.prepare_batch(&reserve(&lead, &reply_id)).await.is_err_and(denied));

    let reserved = operator.activity(&setup, &host).await?;
    let reply_entry = reserved
        .entries
        .iter()
        .find(|entry| entry.handoff_id.as_deref() == Some(reply_id.as_str()))
        .ok_or_else(|| anyhow::anyhow!("missing reply activity"))?;
    assert_eq!(reply_entry.reply_to.as_deref(), Some(handoff_id.as_str()));
    assert_eq!(reply_entry.status.as_deref(), Some("turn_reserved"));
    assert_eq!(reply_entry.reserved_turns, Some(1));
    assert_eq!(reply_entry.turn_limit, Some(3));
    assert_eq!(reply_entry.revision, Some(1));
    assert!(
        reserved
            .entries
            .iter()
            .any(|entry| entry.handoff_id.as_deref() == Some(handoff_id.as_str()) && entry.reply_to.is_none())
    );

    let app = operator.router(&setup, &host);
    let reason = "Authorize one more attempt on the correlated reply";
    let approve = ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(reply_id.clone()),
        expected_revision: Some(1),
        action: Some("approve_turn_2".into()),
        reason: Some(reason.into()),
        request_id: Some("operator-approve-reply-turn-2".into()),
    };
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, approve.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );

    quinn
        .detach(&peer::DetachRequest {
            attachment_ref: lead.attachment.attachment_ref.clone(),
        })
        .await?;
    let ready = operator.activity(&setup, &host).await?;
    let reply_ready = ready
        .entries
        .iter()
        .find(|entry| entry.handoff_id.as_deref() == Some(reply_id.as_str()))
        .ok_or_else(|| anyhow::anyhow!("missing ready reply"))?;
    assert_eq!(reply_ready.status.as_deref(), Some("turn_retry_ready"));
    assert_eq!(reply_ready.reply_to.as_deref(), Some(handoff_id.as_str()));
    assert_eq!(reply_ready.reserved_turns, Some(1));
    assert_eq!(reply_ready.revision, Some(1));

    // Both recipients are detached with one reservation. Only the reply is unresolved.
    let parent = ControlHandoffRequest {
        handoff_id: Some(handoff_id.clone()),
        request_id: Some("operator-approve-answered-parent".into()),
        ..approve.clone()
    };
    assert_eq!(
        app.clone()
            .oneshot(operator.post(CONTROL, parent.encode_to_vec())?)
            .await?
            .status(),
        StatusCode::CONFLICT
    );
    let response = app.oneshot(operator.post(CONTROL, approve.encode_to_vec())?).await?;
    assert_eq!(response.status(), StatusCode::OK);
    let updated = ControlHandoffResponse::decode_from_slice(&to_bytes(response.into_body(), 65536).await?)?;
    assert_eq!(updated.entry.status.as_deref(), Some("turn_retry_approved"));
    assert_eq!(updated.entry.revision, Some(2));
    assert_eq!(updated.entry.reserved_turns, Some(1));
    assert_eq!(updated.entry.turn_limit, Some(3));
    assert_eq!(updated.entry.reply_to.as_deref(), Some(handoff_id.as_str()));

    let lead = quinn.enroll(&enrollment("quinn", "two")).await?;
    assert_eq!(receive(&quinn, &lead).await?, incoming);
    let request = reserve(&lead, &reply_id);
    let (a, b) = tokio::join!(quinn.prepare_batch(&request), quinn.prepare_batch(&request));
    exactly_one_reservation(a, b, 2)?;
    assert!(quinn.prepare_batch(&request).await.is_err_and(denied));

    let reviewer = remy.enroll(&enrollment("remy", "two")).await?;
    assert!(
        remy.prepare_batch(&reserve(&reviewer, &handoff_id))
            .await
            .is_err_and(denied)
    );

    let final_activity = operator.activity(&setup, &host).await?;
    let reply_row = final_activity
        .entries
        .iter()
        .find(|entry| entry.handoff_id.as_deref() == Some(reply_id.as_str()))
        .ok_or_else(|| anyhow::anyhow!("missing final reply"))?;
    assert_eq!(reply_row.status.as_deref(), Some("turn_reserved"));
    assert_eq!(reply_row.reserved_turns, Some(2));
    assert_eq!(reply_row.turn_limit, Some(3));
    assert_eq!(reply_row.revision, Some(2));
    assert_eq!(reply_row.reply_to.as_deref(), Some(handoff_id.as_str()));

    server.stop().await.map_err(|_| anyhow::anyhow!("stop"))?;
    Ok(())
}
