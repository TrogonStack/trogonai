use super::*;

#[tokio::test]
async fn concurrent_claims_share_agent_capacity_across_restart() -> Result<()> {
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
    for n in [1, 2] {
        let task = OfferWorkRequest {
            task_id: Some(format!("task-{n}")),
            offer_id: Some(format!("offer-{n}")),
            correlation_id: Some(format!("review-{n}")),
            ..offer()
        };
        send(&app, &operator, WORK, "OfferWork", &task, StatusCode::OK).await?;
    }
    for name in ["quinn", "remy"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
        setup.grant(name).await?;
    }
    let remy = broker.work("remy").await?;
    let second = broker.work("remy").await?;
    let claim = |n| ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: Some(format!("task-{n}")),
        role_id: offer().role_id,
        budget: Some(2),
        expected_revision: Some(1),
    };
    let left = claim(1);
    let right = claim(2);
    let (a, b) = tokio::join!(remy.claim_work(&left), second.claim_work(&right));
    let (accepted, mut pending) = match (a, b) {
        (Ok(a), Err(e)) => {
            assert!(denied(e));
            (a, right)
        }
        (Err(e), Ok(b)) => {
            assert!(denied(e));
            (b, left)
        }
        _ => anyhow::bail!("only one of two concurrent claims fits the role grant"),
    };
    assert_eq!(accepted.work.claim_budget, Some(2));
    assert!(remy.list_eligible_work(&list()).await?.offers.is_empty());
    assert_eq!(
        broker
            .work("quinn")
            .await?
            .list_eligible_work(&list())
            .await?
            .offers
            .len(),
        1
    );
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = setup.work_host().await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    assert!(remy.claim_work(&pending).await.is_err_and(denied));
    pending.budget = Some(1);
    let smaller = remy.claim_work(&pending).await?;
    assert_eq!(smaller.work.claim_budget, Some(1));
    setup.set_grant("remy", &["verify"], 2, 600_000).await?;
    let renew = RenewWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: accepted.work.task_id.clone(),
        expected_revision: accepted.work.revision,
        fencing_token: accepted.work.fencing_token,
    };
    assert!(remy.renew_work(&renew).await.is_err_and(denied));
    let result = CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: smaller.work.task_id.clone(),
        expected_revision: smaller.work.revision,
        fencing_token: smaller.work.fencing_token,
        result_id: Some("result-2".into()),
        correlation_id: smaller.work.correlation_id.clone(),
        evidence_ref: Some("report-2".into()),
    };
    remy.complete_work(&result).await?;
    let renewed = remy.renew_work(&renew).await?;
    assert_eq!(renewed.work.revision, Some(3));
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    Ok(())
}
