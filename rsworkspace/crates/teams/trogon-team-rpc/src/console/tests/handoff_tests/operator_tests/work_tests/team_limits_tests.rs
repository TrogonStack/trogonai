use super::role_send_tests::{no_worker, ready_role, role_send};
use super::*;
use async_nats::jetstream::kv;
use trogon_team_nats::{WorkCeilings, WorkLimits};

fn ceilings(team_units: u64, team_claims: u64, cumulative_units: u64) -> WorkCeilings {
    WorkCeilings {
        team_units,
        team_claims,
        cumulative_units,
        delegations_per_agent: 4,
    }
}

fn expires_at_ms(ttl_ms: i64) -> Result<u64> {
    Ok(u64::try_from(chrono::Utc::now().timestamp_millis() + ttl_ms)?)
}

async fn provision_work_limits(setup: &Setup) -> Result<WorkLimits> {
    setup
        .js
        .create_key_value(kv::Config {
            bucket: "TEAM_WORK_LIMITS".into(),
            history: 5,
            ..Default::default()
        })
        .await?;
    Ok(WorkLimits::open(&setup.js, setup::tenant(), setup::project()).await?)
}

async fn limited_work_host(setup: &Setup) -> Result<Arc<Host>> {
    let host = setup.work_host().await?;
    let host = Arc::into_inner(host)
        .ok_or_else(|| anyhow::anyhow!("work host still shared"))?
        .with_work_limits(setup.js.clone())
        .await?;
    Ok(Arc::new(host))
}

pub(super) async fn limited_delegation_host(setup: &Setup, maximum: u64) -> Result<Arc<Host>> {
    let limits = provision_work_limits(setup).await?;
    let policy = WorkCeilings {
        delegations_per_agent: maximum,
        ..ceilings(10, 3, 100)
    };
    if let Ok(current) = limits
        .resolve("checkout", u64::try_from(chrono::Utc::now().timestamp_millis())?)
        .await
    {
        assert_eq!(current.delegations_per_agent, maximum);
    } else {
        limits.publish("checkout", policy, expires_at_ms(600_000)?, 0).await?;
    }
    limited_work_host(setup).await
}

fn claim(task: u64, budget: u64) -> ClaimWorkRequest {
    ClaimWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: Some(format!("task-{task}")),
        role_id: offer().role_id,
        budget: Some(budget),
        expected_revision: Some(1),
    }
}

fn renew(accepted: &WorkView) -> RenewWorkRequest {
    RenewWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: accepted.task_id.clone(),
        expected_revision: accepted.revision,
        fencing_token: accepted.fencing_token,
    }
}

fn complete(accepted: &WorkView, result: &str) -> CompleteWorkRequest {
    CompleteWorkRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        task_id: accepted.task_id.clone(),
        expected_revision: accepted.revision,
        fencing_token: accepted.fencing_token,
        result_id: Some(result.into()),
        correlation_id: accepted.correlation_id.clone(),
        evidence_ref: Some(format!("report-{result}")),
    }
}

#[tokio::test]
async fn cross_agent_team_limits_serialize_claims_across_restart() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let limits = provision_work_limits(&setup).await?;
    let deadline = expires_at_ms(120_000)?;
    let mut revision = limits.publish("checkout", ceilings(10, 1, 5), deadline, 0).await?;
    let host = limited_work_host(&setup).await?;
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
    let quinn = broker.work("quinn").await?;
    let remy = broker.work("remy").await?;
    assert!(quinn.claim_work(&claim(1, 0)).await.is_err_and(denied));
    let left = claim(1, 3);
    let right = claim(2, 3);
    let (a, b) = tokio::join!(quinn.claim_work(&left), remy.claim_work(&right));
    let (winner, loser, accepted, pending) = match (a, b) {
        (Ok(a), Err(e)) => {
            assert!(denied(e));
            (&quinn, &remy, a, right)
        }
        (Err(e), Ok(b)) => {
            assert!(denied(e));
            (&remy, &quinn, b, left)
        }
        _ => anyhow::bail!("only one of two independent Agents fits the Team concurrent limit"),
    };
    assert_eq!(accepted.work.claim_budget, Some(3));
    assert_eq!(accepted.work.claim_expires_at_ms, Some(deadline));
    assert!(winner.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(loser.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(loser.claim_work(&pending).await.is_err_and(denied));

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = limited_work_host(&setup).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    assert!(loser.claim_work(&pending).await.is_err_and(denied));
    assert!(winner.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(loser.list_eligible_work(&list()).await?.offers.is_empty());

    // Renewal at both active ceilings extends the same claim.
    revision = limits
        .publish("checkout", ceilings(3, 1, 5), expires_at_ms(600_000)?, revision)
        .await?;
    let accepted = winner.renew_work(&renew(&accepted.work)).await?;
    assert!(accepted.work.claim_expires_at_ms > Some(deadline));
    revision = limits
        .publish("checkout", ceilings(2, 1, 5), expires_at_ms(600_000)?, revision)
        .await?;
    assert!(winner.renew_work(&renew(&accepted.work)).await.is_err_and(denied));
    let finished = winner.complete_work(&complete(&accepted.work, "result-1")).await?;
    assert_eq!(finished.work.status.as_deref(), Some("completed"));

    // The slot is free, but the completed claim consumed three of five units.
    limits
        .publish("checkout", ceilings(10, 1, 5), expires_at_ms(600_000)?, revision)
        .await?;
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    drop(host);
    let host = limited_work_host(&setup).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    assert!(loser.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(loser.claim_work(&pending).await.is_err_and(denied));
    let recovered = loser
        .claim_work(&ClaimWorkRequest {
            budget: Some(2),
            ..pending
        })
        .await?;
    assert_eq!(recovered.work.claim_budget, Some(2));
    assert!(winner.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(loser.list_eligible_work(&list()).await?.offers.is_empty());

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    Ok(())
}

#[tokio::test]
async fn missing_team_limit_policy_fails_closed_but_completion_still_releases() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let limits = provision_work_limits(&setup).await?;
    let host = limited_work_host(&setup).await?;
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
    setup.grant("remy").await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    let holder = broker.work("remy").await?;
    assert!(holder.list_eligible_work(&list()).await.is_err_and(denied));
    let request = role_send(&lead, "open-role");
    assert!(quinn.send(&request).await.is_err_and(denied));
    let deadline = expires_at_ms(600_000)?;
    let mut revision = 0;
    for (units, slots, cumulative) in [(2, 1, 10), (3, 0, 10), (3, 1, 2)] {
        revision = limits
            .publish("checkout", ceilings(units, slots, cumulative), deadline, revision)
            .await?;
        assert!(quinn.send(&request).await.is_err_and(no_worker));
    }
    revision = limits
        .publish("checkout", ceilings(3, 1, 3), deadline, revision)
        .await?;
    let routed = quinn.send(&request).await?;
    assert_eq!(routed.message.recipient_peer_id, reviewer.peer_id);
    host.reconcile(0).await?;
    let task = OfferWorkRequest {
        correlation_id: routed.message.message_id.clone(),
        ..offer()
    };
    send(&app, &operator, WORK, "OfferWork", &task, StatusCode::OK).await?;
    let attachment = &reviewer.attachment.attachment_ref;
    let take = ClaimPrivateWorkRequest {
        claim: claim(1, 3).into(),
        peer_id: attachment.peer_id.clone(),
        connector_id: attachment.connector_id.clone(),
        generation: attachment.generation,
    };
    assert_eq!(holder.list_eligible_work(&list()).await?.offers.len(), 1);
    revision = limits
        .publish("checkout", ceilings(3, 0, 3), deadline, revision)
        .await?;
    assert_eq!(quinn.send(&request).await?, routed);
    assert!(holder.claim_private_work(&take).await.is_err_and(denied));
    limits
        .publish("checkout", ceilings(3, 1, 3), deadline, revision)
        .await?;
    let accepted = holder.claim_private_work(&take).await?;
    assert_eq!(accepted.work.holder_id.as_deref(), Some("remy"));

    setup.js.delete_key_value("TEAM_WORK_LIMITS").await?;
    assert!(holder.renew_work(&renew(&accepted.work)).await.is_err());
    assert!(holder.list_eligible_work(&list()).await.is_err());
    let finished = holder.complete_work(&complete(&accepted.work, "released")).await?;
    assert_eq!(finished.work.status.as_deref(), Some("completed"));
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
