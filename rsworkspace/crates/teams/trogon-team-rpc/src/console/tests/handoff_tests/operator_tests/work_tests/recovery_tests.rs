use super::*;
use std::time::Duration;

#[tokio::test]
async fn lost_worker_reclaim_rejects_late_result_and_commits_once_over_recovered_host() -> Result<()> {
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
    send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await?;
    for name in ["quinn", "remy"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
        // Short grant so the claim lease expires without waiting an hour.
        setup.set_grant(name, &["verify"], 3, 2_500).await?;
    }
    let quinn = broker.work("quinn").await?;
    let claim = ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        role_id: offer().role_id,
        budget: Some(3),
        expected_revision: Some(1),
    };
    let first = quinn.claim_work(&claim).await?;
    assert_eq!(first.work.status.as_deref(), Some("claimed"));
    assert_eq!(first.work.holder_id.as_deref(), Some("quinn"));
    assert_eq!(first.work.fencing_token, Some(1));
    assert_eq!(first.work.revision, Some(2));
    let first_fence = first.work.fencing_token;
    let expires_at = first
        .work
        .claim_expires_at_ms
        .ok_or_else(|| anyhow::anyhow!("missing claim lease"))?;
    // Simulate worker loss before the result is committed.
    drop(quinn);
    drop(app);
    let now = u64::try_from(chrono::Utc::now().timestamp_millis())?;
    tokio::time::sleep(Duration::from_millis(expires_at.saturating_sub(now) + 200)).await;
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(host);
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
    for name in ["quinn", "remy"] {
        // Same connector recovers the managed Session after the host returns.
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
        setup.grant(name).await?;
    }
    let quinn = broker.work("quinn").await?;
    let remy = broker.work("remy").await?;
    let second = trogon_team_rpc::claim_next_for_role(&remy, setup::project(), setup::team(), "reviewer", 3)
        .await?
        .ok_or_else(|| anyhow::anyhow!("expired claim missing from discovery"))?;
    assert_eq!(second.status.as_deref(), Some("claimed"));
    assert_eq!(second.holder_id.as_deref(), Some("remy"));
    assert_eq!(second.fencing_token, Some(2));
    assert_eq!(second.revision, Some(3));
    let mut late = CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        expected_revision: second.revision,
        fencing_token: first_fence,
        result_id: Some("late-first".into()),
        correlation_id: offer().correlation_id,
        evidence_ref: Some("late-output".into()),
    };
    assert!(denied(
        quinn
            .complete_work(&late)
            .await
            .err()
            .ok_or_else(|| anyhow::anyhow!("stale holder completed"))?
    ));
    late.expected_revision = first.work.revision;
    assert!(denied(
        quinn
            .complete_work(&late)
            .await
            .err()
            .ok_or_else(|| anyhow::anyhow!("stale holder completed"))?
    ));
    let result = CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
        expected_revision: second.revision,
        fencing_token: second.fencing_token,
        result_id: Some("result-2".into()),
        correlation_id: offer().correlation_id,
        evidence_ref: Some("output-2".into()),
    };
    let ack = remy.complete_work(&result).await?;
    assert_eq!(ack.work.status.as_deref(), Some("completed"));
    assert_eq!(ack.work.result_id.as_deref(), Some("result-2"));
    assert_eq!(remy.complete_work(&result).await?, ack);
    let get = GetWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: offer().task_id,
    };
    let body = send(&app, &operator, WORK, "GetWork", &get, StatusCode::OK).await?;
    let read = GetWorkResponse::decode_from_slice(&body)?;
    assert_eq!(read.work.revision, Some(4));
    assert_eq!(read.work.status.as_deref(), Some("completed"));
    assert_eq!(read.work.result_id, result.result_id);
    assert!(remy.list_eligible_work(&list()).await?.offers.is_empty());
    assert_eq!(read.work.result_evidence_ref, result.evidence_ref);
    assert_eq!(read.work.result_correlation_id, result.correlation_id);
    assert_eq!(read.work.fencing_token, second.fencing_token);
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn idle_reviewer_claims_an_offer_posted_after_an_empty_scan() -> Result<()> {
    use futures::StreamExt;

    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let work = host.register_work(&service).await?;
    let mut scans = service
        .subscribe("peer.v1.remy.TeamWorkService.ListEligibleWork")
        .await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    broker.rpc("remy").await?.enroll(&enrollment("remy", "one")).await?;
    setup.grant("remy").await?;
    let remy = broker.work("remy").await?;
    let worker = trogon_team_rpc::wait_for_role(
        &remy,
        setup::project(),
        setup::team(),
        "reviewer",
        3,
        Duration::from_secs(10),
    );
    let publish = async {
        // The second discovery request proves the first completed without work.
        for _ in 0..2 {
            tokio::time::timeout(Duration::from_secs(5), scans.next())
                .await?
                .ok_or_else(|| anyhow::anyhow!("missing discovery request"))?;
        }
        send(&app, &operator, WORK, "OfferWork", &offer(), StatusCode::OK).await
    };
    let (claim, offered) = tokio::join!(worker, publish);
    offered?;
    let claim = claim?.ok_or_else(|| anyhow::anyhow!("worker missed the new offer"))?;
    assert_eq!(claim.task_id, offer().task_id);
    assert_eq!(claim.holder_id.as_deref(), Some("remy"));
    assert_eq!(claim.fencing_token, Some(1));
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
