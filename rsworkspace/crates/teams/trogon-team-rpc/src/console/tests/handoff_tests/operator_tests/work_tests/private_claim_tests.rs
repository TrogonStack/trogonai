use super::*;
use crate::console::constants::CONTROL;
use trogon_team_rpc::WorkRpcClient;
use trogonai_proto::peers::v1alpha1 as peer;

fn claim(revision: u64) -> ClaimWorkRequest {
    ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        role_id: offer().role_id,
        budget: Some(3),
        expected_revision: Some(revision),
    }
}

fn private(claim: ClaimWorkRequest, attachment: &peer::AttachmentRef) -> ClaimPrivateWorkRequest {
    ClaimPrivateWorkRequest {
        claim: claim.into(),
        peer_id: attachment.peer_id.clone(),
        connector_id: attachment.connector_id.clone(),
        generation: attachment.generation,
    }
}

fn get() -> GetWorkRequest {
    GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
    }
}

async fn offered(app: &Router, operator: &Operator, revision: u64) -> Result<()> {
    let body = send(app, operator, WORK, "GetWork", &get(), StatusCode::OK).await?;
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.status.as_deref(), Some("offered"));
    assert_eq!(read.work.revision, Some(revision));
    assert!(read.work.holder_id.is_none());
    assert!(read.work.fencing_token.is_none());
    assert!(read.work.claim_budget.is_none());
    Ok(())
}

async fn ready(work: &WorkRpcClient, expected: Option<&str>) -> Result<()> {
    let view = work.list_eligible_work(&list()).await?;
    let matches = view
        .offers
        .iter()
        .filter(|row| row.private_request_ready == Some(true))
        .map(|row| row.task_id.as_deref())
        .collect::<Vec<_>>();
    assert_eq!(matches, expected.map(|id| vec![Some(id)]).unwrap_or_default());
    Ok(())
}

#[tokio::test]
async fn stale_discovery_cannot_take_a_private_reservation_over_tls() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    setup.grant("quinn").await?;
    setup.set_grant("remy", &["verify"], 6, 300_000).await?;
    let sender = broker.work("quinn").await?;
    let recipient = broker.work("remy").await?;

    let accepted = quinn.send(&assignment(&lead, &reviewer, "private-1")).await?;
    let request_id = accepted
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing private request id"))?;
    host.reconcile(0).await?;
    let verification = OfferWorkRequest {
        correlation_id: Some(request_id.clone()),
        ..offer()
    };
    send(&app, &operator, WORK, "OfferWork", &verification, StatusCode::OK).await?;

    ready(&sender, None).await?;
    ready(&recipient, Some("task-1")).await?;
    assert_eq!(recipient.list_eligible_work(&list()).await?.offers[0].revision, Some(1));

    let control = |handoff: &str, revision, action: &str, key: &str| ControlHandoffRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        handoff_id: Some(handoff.to_owned()),
        expected_revision: Some(revision),
        action: Some(action.to_owned()),
        reason: Some("Check private claim gates".into()),
        request_id: Some(key.to_owned()),
    };
    send(
        &app,
        &operator,
        CONTROL,
        "",
        &control(&request_id, 1, "pause", "pause-1"),
        StatusCode::OK,
    )
    .await?;
    ready(&recipient, None).await?;

    let match_head = worker_list(3, true);
    assert!(recipient.list_eligible_work(&match_head).await?.offers.is_empty());
    let take = claim(1);
    send(
        &app,
        &operator,
        WORK,
        "ClaimPrivateWork",
        &private(take.clone(), &reviewer.attachment.attachment_ref),
        StatusCode::NOT_FOUND,
    )
    .await?;
    assert!(
        recipient
            .claim_private_work(&private(take.clone(), &reviewer.attachment.attachment_ref))
            .await
            .is_err_and(denied)
    );
    offered(&app, &operator, 1).await?;
    assert_eq!(recipient.list_eligible_work(&list()).await?.offers.len(), 1);
    assert_eq!(sender.list_eligible_work(&list()).await?.offers.len(), 1);

    send(
        &app,
        &operator,
        CONTROL,
        "",
        &control(&request_id, 2, "resume", "resume-1"),
        StatusCode::OK,
    )
    .await?;
    ready(&recipient, Some("task-1")).await?;
    assert_eq!(recipient.list_eligible_work(&match_head).await?.offers.len(), 1);
    assert!(sender.list_eligible_work(&match_head).await?.offers.is_empty());

    assert!(
        sender
            .claim_private_work(&private(take.clone(), &lead.attachment.attachment_ref))
            .await
            .is_err_and(denied)
    );
    offered(&app, &operator, 1).await?;
    assert_eq!(recipient.list_eligible_work(&list()).await?.offers.len(), 1);

    let stale = reviewer.attachment.attachment_ref.clone();
    remy.detach(&peer::DetachRequest {
        attachment_ref: stale.clone(),
    })
    .await?;
    let current = remy.enroll(&enrollment("remy", "one")).await?;
    assert_eq!(reviewer.peer_id, current.peer_id);
    assert_ne!(stale, current.attachment.attachment_ref);
    assert!(
        recipient
            .claim_private_work(&private(take.clone(), &stale))
            .await
            .is_err_and(denied)
    );
    offered(&app, &operator, 1).await?;
    ready(&recipient, Some("task-1")).await?;

    let held = recipient
        .claim_private_work(&private(take, &current.attachment.attachment_ref))
        .await?;
    assert_eq!(held.work.status.as_deref(), Some("claimed"));
    assert_eq!(held.work.holder_id.as_deref(), Some("remy"));
    assert_eq!(held.work.revision, Some(2));
    assert_eq!(held.work.fencing_token, Some(1));
    assert_eq!(held.work.claim_budget, Some(3));
    assert_eq!(held.work.correlation_id.as_deref(), Some(request_id.as_str()));
    assert!(recipient.list_eligible_work(&list()).await?.offers.is_empty());

    let next = quinn.send(&assignment(&lead, &current, "private-2")).await?;
    let next_id = next
        .message
        .message_id
        .clone()
        .ok_or_else(|| anyhow::anyhow!("missing second private request id"))?;
    host.reconcile(1).await?;
    let second = OfferWorkRequest {
        task_id: Some("task-2".into()),
        offer_id: Some("offer-2".into()),
        correlation_id: Some(next_id.clone()),
        evidence_ref: Some("input-2".into()),
        ..offer()
    };
    send(&app, &operator, WORK, "OfferWork", &second, StatusCode::OK).await?;
    // An unacknowledged request blocks the next one even after a claim.
    ready(&recipient, None).await?;
    let next_claim = ClaimWorkRequest {
        task_id: second.task_id.clone(),
        ..claim(1)
    };
    assert!(
        recipient
            .claim_private_work(&private(next_claim.clone(), &current.attachment.attachment_ref))
            .await
            .is_err_and(denied)
    );
    let prepared = remy
        .prepare_batch(&peer::PrepareBatchRequest {
            attachment_ref: current.attachment.attachment_ref.clone(),
            expected_request_id: Some(request_id.clone()),
            ..Default::default()
        })
        .await?;
    assert_eq!(prepared.batch.message_ids, [request_id.as_str()]);
    remy.acknowledge_batch(&peer::AcknowledgeBatchRequest {
        attachment_ref: current.attachment.attachment_ref.clone(),
        batch_id: prepared.batch.batch_id.clone(),
    })
    .await?;
    ready(&recipient, Some("task-2")).await?;
    send(
        &app,
        &operator,
        CONTROL,
        "",
        &control(&next_id, 1, "cancel", "cancel-2"),
        StatusCode::OK,
    )
    .await?;
    ready(&recipient, None).await?;
    assert!(
        recipient
            .claim_private_work(&private(next_claim, &current.attachment.attachment_ref))
            .await
            .is_err_and(denied)
    );
    let body = send(
        &app,
        &operator,
        WORK,
        "GetWork",
        &GetWorkRequest {
            project_id: setup::project().into(),
            team_id: setup::team().into(),
            task_id: second.task_id.clone(),
        },
        StatusCode::OK,
    )
    .await?;
    let open = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(open.work.status.as_deref(), Some("offered"));
    assert_eq!(open.work.revision, Some(1));
    assert!(open.work.holder_id.is_none());
    assert_eq!(
        recipient
            .list_eligible_work(&list())
            .await?
            .offers
            .iter()
            .filter(|row| row.task_id == second.task_id)
            .count(),
        1
    );

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
