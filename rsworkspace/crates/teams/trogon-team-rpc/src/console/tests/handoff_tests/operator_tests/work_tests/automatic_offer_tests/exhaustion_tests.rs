use super::status_tests::{assert_work, private_request, ready, standing_members, status_key};
use super::*;
use anyhow::ensure;
use std::time::Duration;
use trogonai_proto::peers::v1alpha1 as peer;

/// Short grant so each claim lease expires without waiting an hour.
const SHORT_GRANT_MS: i64 = 2_500;

fn refused(error: trogon_peer_nats::PeerRpcClientError) -> bool {
    matches!(
        error,
        trogon_peer_nats::PeerRpcClientError::Reply(grpc_nats_micro::ReplyError::Service(fault))
            if matches!(
                fault.code().code(),
                trogonai_proto::google::rpc::Code::PERMISSION_DENIED
                    | trogonai_proto::google::rpc::Code::ABORTED
            )
    )
}

fn get(task_id: &str) -> GetWorkRequest {
    GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: Some(task_id.into()),
    }
}

fn claim_private(task_id: &str, revision: u64, attachment: &peer::AttachmentRef) -> ClaimPrivateWorkRequest {
    ClaimPrivateWorkRequest {
        claim: ClaimWorkRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            task_id: Some(task_id.into()),
            role_id: Some("reviewer".into()),
            budget: Some(3),
            expected_revision: Some(revision),
        }
        .into(),
        peer_id: attachment.peer_id.clone(),
        connector_id: attachment.connector_id.clone(),
        generation: attachment.generation,
    }
}

async fn wait_until_ms(deadline_ms: u64) -> Result<()> {
    let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
    let remaining = deadline_ms.saturating_sub(now);
    ensure!(
        (0..=15_000).contains(&remaining),
        "unexpected claim lease remaining={remaining}"
    );
    tokio::time::sleep(Duration::from_millis(remaining + 50)).await;
    Ok(())
}

#[tokio::test]
async fn standing_policy_exhausts_retries_after_three_lost_claims_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;

    let (quinn, remy, lead, _) = standing_members(&broker, &setup).await?;
    let key = "work-retries-exhausted";
    let accepted = quinn.send(&private_request(&lead, key)).await?;
    let request_id = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing private request id"))?;
    host.reconcile(0).await?;
    let task = crate::handoff::automatic_task_id(&request_id);
    assert_eq!(
        setup.task_actors(&task).await?,
        [("service".into(), "team-private-offers".into())]
    );
    assert_work(
        &quinn.status(&status_key(&lead, key)).await?,
        Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_OFFERED),
    );

    let remy_work = broker.work("remy").await?;
    for attempt in 1..=3 {
        let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
        setup.set_grant("remy", &["verify"], 3, SHORT_GRANT_MS).await?;
        let claim = remy_work
            .claim_private_work(&claim_private(&task, attempt, &reviewer.attachment.attachment_ref))
            .await?;
        assert_eq!(claim.work.fencing_token, Some(attempt));
        assert_eq!(claim.work.revision, Some(attempt + 1));
        if attempt == 1 {
            // Presentation settles the delivery outbox. Work recovery must
            // continue to find the task after it leaves the delivery queue.
            let prepared = remy
                .prepare_batch(&peer::PrepareBatchRequest {
                    attachment_ref: reviewer.attachment.attachment_ref.clone(),
                    expected_request_id: Some(request_id.clone()),
                    ..Default::default()
                })
                .await?;
            assert_eq!(prepared.batch.message_ids, [request_id.as_str()]);
            host.reconcile(1).await?;
        }
        let deadline = claim
            .work
            .claim_expires_at_ms
            .ok_or_else(|| anyhow::anyhow!("claim deadline"))?;
        wait_until_ms(deadline).await?;
        let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
        assert_work(
            &quinn.status(&status_key(&lead, key)).await?,
            Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_LEASE_EXPIRED),
        );
    }
    // Even before a scheduler pass, an otherwise eligible worker cannot
    // race recovery and consume another claim.
    setup.grant("remy").await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    assert!(
        remy_work
            .claim_private_work(&claim_private(&task, 4, &reviewer.attachment.attachment_ref))
            .await
            .is_err_and(refused)
    );
    assert_eq!(setup.task_actors(&task).await?.len(), 4);

    // Close by host replacement + reconcile without another worker request.
    drop(remy_work);
    drop(remy);
    drop(quinn);
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(host);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&replacement).await?;
    let work = host.register_work(&replacement).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    setup.grant("remy").await?;

    host.reconcile(1).await?;

    let body = send(&app, &operator, WORK, "GetWork", &get(&task), StatusCode::OK).await?;
    without_private_bytes(&body);
    let closed = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(closed.work.status.as_deref(), Some("cancelled"));
    assert_eq!(closed.work.fencing_token, Some(3));
    assert_eq!(closed.work.holder_id.as_deref(), Some("remy"));
    let closed_revision = closed
        .work
        .revision
        .ok_or_else(|| anyhow::anyhow!("missing closed revision"))?;

    let quinn = broker.rpc("quinn").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let exhausted = quinn.status(&status_key(&lead, key)).await?;
    assert_eq!(exhausted.message.message_id.as_deref(), Some(request_id.as_str()));
    assert_work(
        &exhausted,
        Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_RETRIES_EXHAUSTED),
    );

    let remy = broker.rpc("remy").await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    remy.heartbeat(&ready(&reviewer)).await?;
    let remy_work = broker.work("remy").await?;
    assert!(
        remy_work
            .claim_private_work(&claim_private(
                &task,
                closed_revision,
                &reviewer.attachment.attachment_ref
            ))
            .await
            .is_err_and(refused)
    );
    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(activity.entries[0].handoff_id.as_deref(), Some(request_id.as_str()));
    assert_eq!(activity.entries[0].automatic_task_id.as_deref(), Some(task.as_str()));
    assert_eq!(
        activity.entries[0].automatic_work_status.as_deref(),
        Some("retries_exhausted")
    );
    // Delivery status stays separate from the automatic Work failure reason.
    assert_eq!(activity.entries[0].status.as_deref(), Some("prepared"));
    assert_eq!(closed_revision, 5);
    assert_eq!(
        setup.task_actors(&task).await?.last(),
        Some(&("service".into(), "team-private-offers".into()))
    );

    host.reconcile(2).await?;
    let again = operator.activity(&setup, &host).await?;
    assert_eq!(
        again
            .entries
            .iter()
            .filter(|entry| entry.automatic_work_status.as_deref() == Some("retries_exhausted"))
            .count(),
        1
    );
    let body = send(&app, &operator, WORK, "GetWork", &get(&task), StatusCode::OK).await?;
    let still = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(still.work.revision, Some(closed_revision));
    assert_eq!(still.work.status.as_deref(), Some("cancelled"));

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

fn without_private_bytes(body: &[u8]) {
    assert!(!body.windows(PRIVATE.len()).any(|part| part == PRIVATE.as_bytes()));
}

// Simulate the loss of the only encrypted body in this isolated broker after
// acceptance. The scheduler must wait for a durable disposition before closing Work.
#[tokio::test]
async fn unavailable_private_content_closes_the_verified_offer_once() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host_options(false, true).await?;
    let peers = host.register(&service).await?;
    setup.js.query_account().await?;
    let (quinn, _remy, lead, _) = standing_members(&broker, &setup).await?;
    let key = "lost-request";
    let accepted = quinn.send(&private_request(&lead, key)).await?;
    let id = accepted
        .message
        .message_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing assignment"))?;
    let locator = accepted
        .message
        .content_ref
        .storage_ref
        .value
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing locator"))?;
    let vault = setup.js.get_key_value("PEER_VAULT_demo").await?;
    vault.delete(format!("content.{locator}")).await?;
    host.reconcile(0).await?;
    let task = crate::handoff::automatic_task_id(id);
    assert_eq!(setup.task_actors(&task).await?.len(), 1);
    host.reconcile(1).await?;
    host.reconcile(2).await?;
    let receipt = quinn.status(&status_key(&lead, key)).await?;
    assert_eq!(receipt.message, accepted.message);
    assert_eq!(
        receipt.status.and_then(|s| s.as_known()),
        Some(peer::MessageStatus::MESSAGE_STATUS_UNAVAILABLE)
    );
    assert_eq!(
        receipt.work_status.and_then(|s| s.as_known()),
        Some(peer::PrivateWorkStatus::PRIVATE_WORK_STATUS_DELIVERY_FAILED)
    );
    assert_eq!(setup.task_actors(&task).await?.len(), 2);
    let operator = Operator::new().await?;
    let activity = operator.activity(&setup, &host).await?;
    assert_eq!(activity.entries.len(), 1);
    assert_eq!(
        activity.entries[0].automatic_work_status.as_deref(),
        Some("delivery_failed")
    );
    assert_eq!(activity.entries[0].status.as_deref(), Some("unavailable"));
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
