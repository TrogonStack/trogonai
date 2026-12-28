use super::super::super::{denied, receive};
use super::*;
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

fn bound(offer: OfferWorkRequest, recipient: &str) -> OfferPrivateWorkRequest {
    OfferPrivateWorkRequest {
        offer: offer.into(),
        recipient_agent_id: Some(recipient.into()),
    }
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
async fn signed_private_offer_binds_remy_and_denies_same_role_peers_over_tls() -> Result<()> {
    check_private_offer("sage").await
}

#[tokio::test]
async fn another_session_of_the_bound_agent_cannot_see_or_use_the_offer_over_tls() -> Result<()> {
    check_private_offer("remy").await
}

async fn check_private_offer(other_agent: &str) -> Result<()> {
    let broker = Broker::with_sage().await?;
    let service = broker.service().await?;
    let setup = Setup::with_callers(
        jetstream::new(service.clone()),
        &[("quinn", "quinn"), ("remy", "remy"), ("sage", other_agent)],
    )
    .await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;

    let quinn = broker.rpc("quinn").await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let lead = quinn.enroll(&enrollment("quinn", "one")).await?;
    let reviewer = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    setup.grant("remy").await?;
    if other_agent != "remy" {
        setup.grant(other_agent).await?;
    }
    let remy_work = broker.work("remy").await?;
    let sage_work = broker.work("sage").await?;

    let accepted = quinn.send(&assignment(&lead, &reviewer, "bound-1")).await?;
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
    send(
        &app,
        &operator,
        WORK,
        "OfferPrivateWork",
        &bound(verification.clone(), "sage"),
        StatusCode::FORBIDDEN,
    )
    .await?;
    let private_offer = bound(verification.clone(), "remy");
    let posted = send(
        &app,
        &operator,
        WORK,
        "OfferPrivateWork",
        &private_offer,
        StatusCode::OK,
    )
    .await?;
    let offered = OfferPrivateWorkResponse::decode_from_slice(&posted)?;
    assert_eq!(offered.work.status.as_deref(), Some("offered"));
    assert_eq!(offered.work.revision, Some(1));
    assert_eq!(offered.work.private_recipient_agent_id.as_deref(), Some("remy"));
    assert_eq!(offered.work.correlation_id.as_deref(), Some(request_id.as_str()));
    assert_eq!(
        send(
            &app,
            &operator,
            WORK,
            "OfferPrivateWork",
            &private_offer,
            StatusCode::OK
        )
        .await?,
        posted
    );
    send(
        &app,
        &operator,
        WORK,
        "OfferPrivateWork",
        &bound(verification, "sage"),
        StatusCode::FORBIDDEN,
    )
    .await?;

    let body = send(&app, &operator, WORK, "GetWork", &get(), StatusCode::OK).await?;
    let admin = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(admin.work.private_recipient_agent_id.as_deref(), Some("remy"));
    assert_eq!(admin.work.status.as_deref(), Some("offered"));
    assert!(admin.work.holder_id.is_none());

    assert!(sage_work.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(sage_work.get_work(&get()).await.is_err_and(denied));
    assert!(sage_work.claim_work(&claim(1)).await.is_err_and(denied));
    assert!(
        sage_work
            .claim_private_work(&private(claim(1), &helper.attachment.attachment_ref))
            .await
            .is_err_and(denied)
    );

    ready(&remy_work, Some("task-1")).await?;
    let remy_view = remy_work.list_eligible_work(&list()).await?;
    assert_eq!(remy_view.offers.len(), 1);
    assert_eq!(remy_view.offers[0].task_id, offer().task_id);
    assert_eq!(remy_view.offers[0].revision, Some(1));
    assert_eq!(remy_view.offers[0].private_only, Some(true));
    assert_eq!(remy_view.offers[0].private_request_ready, Some(true));
    assert_eq!(remy_work.list_eligible_work(&worker_list(3, true)).await?, remy_view);
    assert!(
        remy_work
            .list_eligible_work(&worker_list(3, false))
            .await?
            .offers
            .is_empty()
    );
    assert!(
        sage_work
            .list_eligible_work(&worker_list(3, true))
            .await?
            .offers
            .is_empty()
    );
    let remy_read = remy_work.get_work(&get()).await?;
    assert_eq!(remy_read.work.private_recipient_agent_id.as_deref(), Some("remy"));
    assert_eq!(remy_read.work.status.as_deref(), Some("offered"));
    assert!(remy_work.claim_work(&claim(1)).await.is_err_and(denied));

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);
    drop(remy_work);
    drop(sage_work);
    drop(quinn);
    drop(remy);
    drop(sage);
    service.drain().await?;

    let replacement = broker.service().await?;
    let setup = setup.reopen(jetstream::new(replacement.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&replacement).await?;
    let work = host.register_work(&replacement).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    let remy = broker.rpc("remy").await?;
    let sage = broker.rpc("sage").await?;
    let current = remy.enroll(&enrollment("remy", "one")).await?;
    let helper = sage.enroll(&enrollment("sage", "one")).await?;
    assert_eq!(reviewer.peer_id, current.peer_id);
    setup.grant("remy").await?;
    if other_agent != "remy" {
        setup.grant(other_agent).await?;
    }
    let remy_work = broker.work("remy").await?;
    let sage_work = broker.work("sage").await?;

    let body = send(&app, &operator, WORK, "GetWork", &get(), StatusCode::OK).await?;
    let replayed = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(replayed.work.private_recipient_agent_id.as_deref(), Some("remy"));
    assert_eq!(replayed.work.status.as_deref(), Some("offered"));
    assert_eq!(replayed.work.revision, Some(1));
    assert_eq!(replayed.work.correlation_id.as_deref(), Some(request_id.as_str()));
    assert!(sage_work.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(sage_work.get_work(&get()).await.is_err_and(denied));
    assert!(sage_work.claim_work(&claim(1)).await.is_err_and(denied));
    assert!(remy_work.claim_work(&claim(1)).await.is_err_and(denied));

    let prepared = receive(&remy, &current).await?;
    assert_eq!(prepared.batch.message_ids, [request_id.as_str()]);
    ready(&remy_work, Some("task-1")).await?;
    assert!(
        sage_work
            .claim_private_work(&private(claim(1), &helper.attachment.attachment_ref))
            .await
            .is_err_and(denied)
    );
    let held = remy_work
        .claim_private_work(&private(claim(1), &current.attachment.attachment_ref))
        .await?;
    assert_eq!(held.work.status.as_deref(), Some("claimed"));
    assert_eq!(held.work.holder_id.as_deref(), Some("remy"));
    assert_eq!(held.work.revision, Some(2));
    assert_eq!(held.work.fencing_token, Some(1));
    assert_eq!(held.work.claim_budget, Some(3));
    assert_eq!(held.work.correlation_id.as_deref(), Some(request_id.as_str()));
    assert_eq!(held.work.private_recipient_agent_id.as_deref(), Some("remy"));
    let replay = send(
        &app,
        &operator,
        WORK,
        "OfferPrivateWork",
        &private_offer,
        StatusCode::OK,
    )
    .await?;
    assert_eq!(
        OfferPrivateWorkResponse::decode_from_slice(&replay)?.work.revision,
        Some(2)
    );
    assert!(sage_work.get_work(&get()).await.is_err_and(denied));
    assert!(remy_work.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(sage_work.list_eligible_work(&list()).await?.offers.is_empty());

    let renew = RenewWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        expected_revision: held.work.revision,
        fencing_token: held.work.fencing_token,
    };
    assert!(sage_work.renew_work(&renew).await.is_err_and(denied));
    let result = CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        expected_revision: held.work.revision,
        fencing_token: held.work.fencing_token,
        result_id: Some("review-result".into()),
        correlation_id: Some(request_id),
        evidence_ref: Some("review-output".into()),
    };
    assert!(sage_work.complete_work(&result).await.is_err_and(denied));
    let completed = remy_work.complete_work(&result).await?;
    assert_eq!(completed.work.private_recipient_agent_id.as_deref(), Some("remy"));
    assert_eq!(remy_work.complete_work(&result).await?, completed);
    assert!(sage_work.complete_work(&result).await.is_err_and(denied));
    assert!(sage_work.get_work(&get()).await.is_err_and(denied));
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
