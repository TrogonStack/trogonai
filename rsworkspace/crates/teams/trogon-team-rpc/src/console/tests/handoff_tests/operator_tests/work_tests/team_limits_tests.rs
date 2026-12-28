use super::role_send_tests::{no_worker, ready_role, role_send};
use super::*;
use trogon_team_nats::WorkCeilings;

fn ceilings(team_units: u64, team_claims: u64, cumulative_units: u64) -> WorkCeilings {
    WorkCeilings {
        team_units,
        team_claims,
        cumulative_units,
        delegations_per_agent: 4,
    }
}

fn assert_work_usage(
    read: &GetRoleGrantResponse,
    revision: u64,
    deadline: u64,
    limits: WorkCeilings,
    reserved: u64,
    claims: u64,
    completed: u64,
) {
    assert!(
        read.reservations_observed_at_ms
            .is_some_and(|time| time > 0 && time < deadline)
    );
    let usage = &read.work_usage;
    assert_eq!(usage.policy_revision, Some(revision));
    assert_eq!(usage.expires_at_ms, Some(deadline));
    assert_eq!(usage.reserved_units, Some(reserved));
    assert_eq!(usage.unit_limit, Some(limits.team_units));
    assert_eq!(usage.active_claims, Some(claims));
    assert_eq!(usage.claim_limit, Some(limits.team_claims));
    assert_eq!(usage.completed_units, Some(completed));
    assert_eq!(usage.cumulative_limit, Some(limits.cumulative_units));
    assert_eq!(usage.outstanding_delegations, Some(0));
    assert_eq!(usage.delegation_limit, Some(limits.delegations_per_agent));
}

fn expires_at_ms(ttl_ms: i64) -> Result<u64> {
    Ok(u64::try_from(chrono::Utc::now().timestamp_millis() + ttl_ms)?)
}

pub(super) async fn limited_work_host(setup: &Setup) -> Result<Arc<Host>> {
    with_limits(setup, false).await
}

async fn with_limits(setup: &Setup, automatic: bool) -> Result<Arc<Host>> {
    let host = setup.work_host_options(true, automatic).await?;
    let host = Arc::into_inner(host)
        .ok_or_else(|| anyhow::anyhow!("work host still shared"))?
        .with_work_limits(setup.js.clone())
        .await?;
    Ok(Arc::new(host))
}

pub(super) async fn limited_delegation_host(setup: &Setup, maximum: u64) -> Result<Arc<Host>> {
    limited_role_host(setup, maximum, false).await
}

pub(super) async fn limited_role_host(setup: &Setup, maximum: u64, automatic: bool) -> Result<Arc<Host>> {
    let limits = setup.provision_work_limits().await?;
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
    with_limits(setup, automatic).await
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
    let limits = setup.provision_work_limits().await?;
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
    let idle = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(idle.reserved_claim_budget, Some(0));
    assert_work_usage(&idle, revision, deadline, ceilings(10, 1, 5), 0, 0, 0);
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
    let holder = accepted
        .work
        .holder_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing holder"))?;
    let other = if holder == "quinn" { "remy" } else { "quinn" };
    let held = read_role_grant(&app, &operator, holder).await?;
    assert_eq!(held.reserved_claim_budget, Some(3));
    assert_work_usage(&held, revision, deadline, ceilings(10, 1, 5), 3, 1, 0);
    let idle = read_role_grant(&app, &operator, other).await?;
    assert_eq!(idle.reserved_claim_budget, Some(0));
    assert_work_usage(&idle, revision, deadline, ceilings(10, 1, 5), 3, 1, 0);

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    drop(app);
    drop(host);

    let host = limited_work_host(&setup).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
    assert!(loser.claim_work(&pending).await.is_err_and(denied));
    assert!(winner.list_eligible_work(&list()).await?.offers.is_empty());
    assert!(loser.list_eligible_work(&list()).await?.offers.is_empty());
    let held = read_role_grant(&app, &operator, holder).await?;
    assert_eq!(held.reserved_claim_budget, Some(3));
    assert_work_usage(&held, revision, deadline, ceilings(10, 1, 5), 3, 1, 0);

    // Renewal at both active ceilings extends the same claim.
    let reduced = expires_at_ms(600_000)?;
    revision = limits.publish("checkout", ceilings(3, 1, 5), reduced, revision).await?;
    let accepted = winner.renew_work(&renew(&accepted.work)).await?;
    assert!(accepted.work.claim_expires_at_ms > Some(deadline));
    let held = read_role_grant(&app, &operator, holder).await?;
    assert_eq!(held.reserved_claim_budget, Some(3));
    assert_work_usage(&held, revision, reduced, ceilings(3, 1, 5), 3, 1, 0);
    let cut = expires_at_ms(600_000)?;
    revision = limits.publish("checkout", ceilings(2, 1, 5), cut, revision).await?;
    assert!(winner.renew_work(&renew(&accepted.work)).await.is_err_and(denied));
    let held = read_role_grant(&app, &operator, holder).await?;
    assert_eq!(held.reserved_claim_budget, Some(3));
    assert_work_usage(&held, revision, cut, ceilings(2, 1, 5), 3, 1, 0);
    let finished = winner.complete_work(&complete(&accepted.work, "result-1")).await?;
    assert_eq!(finished.work.status.as_deref(), Some("completed"));
    let done = read_role_grant(&app, &operator, holder).await?;
    assert_eq!(done.reserved_claim_budget, Some(0));
    assert_work_usage(&done, revision, cut, ceilings(2, 1, 5), 0, 0, 3);

    // The slot is free, but the completed claim consumed three of five units.
    let recovered_deadline = expires_at_ms(600_000)?;
    revision = limits
        .publish("checkout", ceilings(10, 1, 5), recovered_deadline, revision)
        .await?;
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    drop(app);
    drop(host);
    let host = limited_work_host(&setup).await?;
    let work = host.register_work(&service).await?;
    setup.js.query_account().await?;
    let app = operator.router(&setup, &host);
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
    let recovered_holder = recovered
        .work
        .holder_id
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("missing recovered holder"))?;
    let recovered_read = read_role_grant(&app, &operator, recovered_holder).await?;
    assert_eq!(recovered_read.reserved_claim_budget, Some(2));
    assert_work_usage(
        &recovered_read,
        revision,
        recovered_deadline,
        ceilings(10, 1, 5),
        2,
        1,
        3,
    );

    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    Ok(())
}

#[tokio::test]
async fn missing_team_limit_policy_fails_closed_but_completion_still_releases() -> Result<()> {
    let broker = Broker::start().await?;
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let limits = setup.provision_work_limits().await?;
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
        // Each refusal must be attributable to the policy, with both peers live.
        let lead = super::handoff_limits_tests::renew_session(&quinn, "quinn").await?;
        remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
        let refused = quinn.send(&role_send(&lead, "open-role")).await;
        assert!(
            refused.is_err_and(no_worker),
            "unexpected routing result for {units}/{slots}/{cumulative}"
        );
    }
    revision = limits
        .publish("checkout", ceilings(3, 1, 3), deadline, revision)
        .await?;
    let lead = super::handoff_limits_tests::renew_session(&quinn, "quinn").await?;
    let request = role_send(&lead, "open-role");
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    let routed = quinn.send(&request).await?;
    assert_eq!(routed.message.recipient_peer_id, reviewer.peer_id);
    host.reconcile(0).await?;
    let task = OfferWorkRequest {
        correlation_id: routed.message.message_id.clone(),
        ..offer()
    };
    send(&app, &operator, WORK, "OfferWork", &task, StatusCode::OK).await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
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
    let lead = super::handoff_limits_tests::renew_session(&quinn, "quinn").await?;
    let request = role_send(&lead, "open-role");
    assert_eq!(quinn.send(&request).await?, routed);
    assert!(holder.claim_private_work(&take).await.is_err_and(denied));
    let frozen = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(frozen.work_usage.claim_limit, Some(0));
    revision = limits
        .publish("checkout", ceilings(3, 1, 3), deadline, revision)
        .await?;
    remy.heartbeat(&ready_role(&reviewer, "reviewer", 3)).await?;
    let accepted = holder.claim_private_work(&take).await?;
    assert_eq!(accepted.work.holder_id.as_deref(), Some("remy"));
    let before = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(before.reserved_claim_budget, Some(3));
    assert_work_usage(&before, revision, deadline, ceilings(3, 1, 3), 3, 1, 0);

    setup.js.delete_key_value("TEAM_WORK_LIMITS").await?;
    assert!(holder.renew_work(&renew(&accepted.work)).await.is_err());
    assert!(holder.list_eligible_work(&list()).await.is_err());
    let missing = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(missing.grant.claim_capacity, Some(3));
    assert_eq!(missing.reserved_claim_budget, Some(3));
    assert!(missing.reservations_observed_at_ms.is_some_and(|time| time > 0));
    assert!(!missing.work_usage.is_set());
    let finished = holder.complete_work(&complete(&accepted.work, "released")).await?;
    assert_eq!(finished.work.status.as_deref(), Some("completed"));
    let released = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(released.reserved_claim_budget, Some(0));
    assert!(released.reservations_observed_at_ms.is_some_and(|time| time > 0));
    assert!(!released.work_usage.is_set());
    work.stop().await.map_err(|_| anyhow::anyhow!("stop work"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}

#[tokio::test]
async fn incomplete_delegation_scan_withholds_team_usage_without_hiding_agent_grant() -> Result<()> {
    let broker = Broker::start().await?;
    let setup = Setup::new(jetstream::new(broker.service().await?)).await?;
    let host = limited_delegation_host(&setup, 1).await?;
    let operator = Operator::new().await?;
    operator.activity(&setup, &host).await?;
    let app = operator.router(&setup, &host);
    setup.grant("remy").await?;
    let before = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(before.work_usage.outstanding_delegations, Some(0));

    // Lose the queue in this test's isolated account. A missing history
    // must not be presented as an available delegation slot.
    let stream = format!("PENDING_ROLE_{}", hex::encode(setup::tenant().value));
    setup.js.delete_stream(stream).await?;
    let after = read_role_grant(&app, &operator, "remy").await?;
    assert_eq!(before.grant, after.grant);
    assert_eq!(after.reserved_claim_budget, Some(0));
    assert!(after.reservations_observed_at_ms.is_some());
    assert!(!after.work_usage.is_set());
    Ok(())
}
