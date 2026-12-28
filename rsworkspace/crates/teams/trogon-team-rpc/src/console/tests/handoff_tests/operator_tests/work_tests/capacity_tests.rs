use super::*;
use crate::console::constants::ROLE;

async fn assert_reservations(
    app: &Router,
    operator: &Operator,
    agent: &str,
    reserved: u64,
    capacity: u64,
) -> Result<()> {
    let request = GetRoleGrantRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: agent.into() }.into(),
        agent_revision: Some(1),
    };
    let wire = send(app, operator, ROLE, "GetRoleGrant", &request, StatusCode::OK).await?;
    let read = GetRoleGrantResponse::decode_from_slice(&wire)?;
    assert_eq!(read.grant.agent_id, request.agent_id);
    assert_eq!(read.grant.claim_capacity, Some(capacity));
    assert_eq!(read.reserved_claim_budget, Some(reserved));
    assert!(read.reservations_observed_at_ms.is_some_and(|time| time > 0));
    Ok(())
}

#[tokio::test]
async fn concurrent_claims_share_agent_capacity_across_restart() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.configured_work_host(true).await?;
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
    assert_reservations(&app, &operator, "remy", 0, 3).await?;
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
    assert_reservations(&app, &operator, "remy", 2, 3).await?;
    assert_reservations(&app, &operator, "quinn", 0, 3).await?;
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

    let host = setup.configured_work_host(true).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    assert_reservations(&app, &operator, "remy", 2, 3).await?;
    assert!(remy.claim_work(&pending).await.is_err_and(denied));
    pending.budget = Some(1);
    let smaller = remy.claim_work(&pending).await?;
    assert_eq!(smaller.work.claim_budget, Some(1));
    assert_reservations(&app, &operator, "remy", 3, 3).await?;
    setup.set_grant("remy", &["verify"], 2, 600_000).await?;
    assert_reservations(&app, &operator, "remy", 3, 2).await?;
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
    assert_reservations(&app, &operator, "remy", 2, 2).await?;
    let renewed = remy.renew_work(&renew).await?;
    assert_eq!(renewed.work.revision, Some(3));
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    Ok(())
}

#[tokio::test]
async fn work_outage_withholds_reservations_but_allows_grant_revocation() -> Result<()> {
    let broker = Broker::start().await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    let host = setup.configured_work_host(true).await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);
    setup.grant("remy").await?;
    assert_reservations(&app, &operator, "remy", 0, 3).await?;

    // Only the isolated broker's Work stream is unavailable.
    let config = trogon_team_nats::WorkStoreConfig::new(setup::tenant(), std::num::NonZeroU32::MIN)?;
    setup.js.delete_stream(config.stream_name()).await?;
    let request = GetRoleGrantRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        agent_id: AgentId { value: "remy".into() }.into(),
        agent_revision: Some(1),
    };
    let wire = send(&app, &operator, ROLE, "GetRoleGrant", &request, StatusCode::OK).await?;
    let read = GetRoleGrantResponse::decode_from_slice(&wire)?;
    assert_eq!(read.grant.claim_capacity, Some(3));
    assert!(read.reserved_claim_budget.is_none());
    assert!(read.reservations_observed_at_ms.is_none());
    let revoke = RevokeRoleGrantRequest {
        project_id: request.project_id,
        team_id: request.team_id,
        agent_id: request.agent_id,
        agent_revision: request.agent_revision,
        expected_revision: read.grant.revision,
    };
    send(&app, &operator, ROLE, "RevokeRoleGrant", &revoke, StatusCode::OK).await?;
    Ok(())
}
