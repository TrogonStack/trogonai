#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{
    Budget, CallerId, CancelWork, CapabilityId, ClaimWork, ClaimWorkParams, CompleteWork, CompleteWorkParams,
    CorrelationId, EvidenceRef, FencingToken, OfferId, OfferWork, PrivateRecipient, ResultId, RoleId, TaskId,
    UnixMillis, WorkError, WorkPhase, WorkScope, WorkStreamId,
};
use trogon_team_nats::WorkLimit;
use trogon_team_nats::work::WorkReservations;

use trogon_team_nats::{
    RoleAssignment, WorkApi, WorkDispatchError, WorkJetStreamStore, WorkListError, WorkStoreConfig,
};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn limit(team_units: u64, team_claims: u64, cumulative_units: u64) -> WorkLimit {
    WorkLimit {
        team_units,
        team_claims,
        cumulative_units,
        delegations_per_agent: 4,
        direct_messages_per_agent: None,
        active_handoffs_per_agent: None,
        revision: 1,
        expires_at: 1_000,
    }
}

fn stream() -> WorkStreamId {
    WorkStreamId::try_from(WorkScope::new("tenant", "shop", "checkout", TaskId::new("verify-retry").unwrap()).unwrap())
        .unwrap()
}

fn config() -> TestResult<WorkStoreConfig> {
    Ok(WorkStoreConfig::new(
        trogonai_proto::teams::TenantId { value: "tenant".into() },
        NonZeroU32::new(1_048_576).ok_or("budget")?,
    )?)
}

fn offer() -> OfferWork {
    OfferWork::new(
        stream(),
        OfferId::new("offer-1").unwrap(),
        RoleId::new("tester").unwrap(),
        CorrelationId::new("corr-1").unwrap(),
        EvidenceRef::new("ev-1").unwrap(),
        vec![CapabilityId::new("payments.test").unwrap()],
        Budget::new(10),
    )
}

fn claim(revision: u64, caller: &str, now: u64, expires: u64) -> ClaimWork {
    ClaimWork::new(ClaimWorkParams {
        stream: stream(),
        expected_revision: NonZeroU64::new(revision).unwrap(),
        caller: CallerId::new(caller).unwrap(),
        role: RoleId::new("tester").unwrap(),
        live_roles: [RoleId::new("tester").unwrap()].into(),
        capabilities: [CapabilityId::new("payments.test").unwrap()].into(),
        capacity: Budget::new(20),
        budget: Budget::new(5),
        now: UnixMillis::new(now),
        expires_at: UnixMillis::new(expires),
    })
}

#[tokio::test]
async fn durable_claim_race_has_one_winner_and_recovery_rejects_late_results() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);
    let offered = api.offer(offer()).await?;
    assert_eq!(offered.revision(), Some(1));
    assert!(matches!(offered.phase(), WorkPhase::Offered { .. }));
    assert_eq!(api.offer(offer()).await?.revision(), Some(1));

    let left = api.clone();
    let right = api.clone();
    let (first, second) = tokio::join!(
        left.claim(claim(1, "kit", 100, 200)),
        right.claim(claim(1, "sol", 100, 200))
    );
    let mut outcomes = [first, second];
    outcomes.sort_by_key(|result| match result {
        Ok(_) => 0,
        Err(WorkDispatchError::Conflict) => 1,
        Err(_) => 2,
    });
    let winner = outcomes[0].as_ref().expect("one claim must win");
    // A later read can also observe the winning claim before trying to append.
    assert!(matches!(
        outcomes[1],
        Err(WorkDispatchError::Conflict | WorkDispatchError::Decide(WorkError::ClaimHeld))
    ));
    assert_eq!(winner.revision(), Some(2));
    assert_eq!(winner.fencing_token(), Some(FencingToken::INITIAL));
    let winner_caller = match winner.phase() {
        WorkPhase::Claimed { caller, .. } => caller.as_str().to_string(),
        other => panic!("expected claimed work, got {other:?}"),
    };

    drop(api);
    let recovered = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);
    let live = recovered.get(&stream()).await?;
    assert_eq!(live.revision(), Some(2));
    assert_eq!(live.fencing_token(), Some(FencingToken::INITIAL));

    let expired = recovered
        .claim(claim(2, if winner_caller == "kit" { "sol" } else { "kit" }, 250, 400))
        .await?;
    assert_eq!(expired.revision(), Some(3));
    assert_eq!(expired.fencing_token(), Some(FencingToken::new(2)?));

    let late = recovered
        .complete(CompleteWork::new(CompleteWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(3).unwrap(),
            fencing_token: FencingToken::INITIAL,
            caller: CallerId::new(winner_caller).unwrap(),
            result_id: ResultId::new("late").unwrap(),
            correlation: CorrelationId::new("corr-late").unwrap(),
            evidence: EvidenceRef::new("ev-late").unwrap(),
            now: UnixMillis::new(300),
        }))
        .await;
    assert_eq!(late, Err(WorkDispatchError::Decide(WorkError::StaleFence)));

    let successor = match expired.phase() {
        WorkPhase::Claimed { caller, .. } => caller.clone(),
        other => panic!("expected claimed work, got {other:?}"),
    };
    let done = recovered
        .complete(CompleteWork::new(CompleteWorkParams {
            stream: stream(),
            expected_revision: NonZeroU64::new(3).unwrap(),
            fencing_token: FencingToken::new(2)?,
            caller: successor,
            result_id: ResultId::new("ok").unwrap(),
            correlation: CorrelationId::new("corr-ok").unwrap(),
            evidence: EvidenceRef::new("ev-ok").unwrap(),
            now: UnixMillis::new(300),
        }))
        .await?;
    assert!(matches!(done.phase(), WorkPhase::Completed { .. }));
    let completed_caller = match done.phase() {
        WorkPhase::Completed { caller, .. } => CallerId::new(caller.as_str())?,
        _ => unreachable!(),
    };
    assert_eq!(
        recovered
            .complete(CompleteWork::new(CompleteWorkParams {
                stream: stream(),
                expected_revision: NonZeroU64::new(4).unwrap(),
                fencing_token: FencingToken::new(2)?,
                caller: completed_caller,
                result_id: ResultId::new("ok").unwrap(),
                correlation: CorrelationId::new("corr-ok").unwrap(),
                evidence: EvidenceRef::new("ev-ok").unwrap(),
                now: UnixMillis::new(301),
            }))
            .await?
            .revision(),
        Some(4)
    );
    Ok(())
}

#[tokio::test]
async fn opaque_task_scopes_stay_independent_across_reopen() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = Arc::new(WorkApi::new(
        WorkJetStreamStore::open(broker.jetstream().await, &config).await?,
    ));
    for task in ["a:b", "a", "verify"] {
        let id = WorkStreamId::try_from(WorkScope::new("tenant", "shop", "checkout", TaskId::new(task)?)?)?;
        let view = api
            .offer(OfferWork::new(
                id.clone(),
                OfferId::new(format!("offer-{task}")).unwrap(),
                RoleId::new("tester").unwrap(),
                CorrelationId::new("corr").unwrap(),
                EvidenceRef::new("ev").unwrap(),
                vec![],
                Budget::new(1),
            ))
            .await?;
        assert_eq!(view.stream, id);
        assert_eq!(view.revision(), Some(1));
    }
    drop(api);
    let reopened = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);
    let kept = reopened
        .get(&WorkStreamId::try_from(WorkScope::new(
            "tenant",
            "shop",
            "checkout",
            TaskId::new("a:b")?,
        )?)?)
        .await?;
    assert_eq!(kept.revision(), Some(1));
    Ok(())
}

fn work(project: &str, team: &str, task: &str) -> WorkStreamId {
    WorkStreamId::try_from(WorkScope::new("tenant", project, team, TaskId::new(task).unwrap()).unwrap()).unwrap()
}

fn offer_for(stream: WorkStreamId, offer: &str, role: &str, caps: &[&str], budget: u64) -> OfferWork {
    OfferWork::new(
        stream,
        OfferId::new(offer).unwrap(),
        RoleId::new(role).unwrap(),
        CorrelationId::new("corr").unwrap(),
        EvidenceRef::new("ev").unwrap(),
        caps.iter().map(|cap| CapabilityId::new(*cap).unwrap()).collect(),
        Budget::new(budget),
    )
}

fn assignment(roles: &[&str], caps: &[&str], capacity: u64, expires_at: u64) -> RoleAssignment {
    assignment_for("kit", roles, caps, capacity, expires_at)
}

fn assignment_for(agent_id: &str, roles: &[&str], caps: &[&str], capacity: u64, expires_at: u64) -> RoleAssignment {
    RoleAssignment {
        tenant_id: "tenant".into(),
        project_id: "shop".into(),
        team_id: "checkout".into(),
        agent_id: agent_id.into(),
        agent_revision: 1,
        roles: roles.iter().map(|role| (*role).into()).collect(),
        capabilities: caps.iter().map(|cap| (*cap).into()).collect(),
        claim_capacity: capacity,
        expires_at,
    }
}

#[tokio::test]
async fn list_eligible_filters_visibility_cross_team_overflow_and_expiry() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);
    let grant = assignment(&["tester"], &["payments.test"], 20, 1_000);

    assert!(api.list_eligible(&grant, 100, 8).await?.is_empty());

    let visible = work("shop", "checkout", "alpha");
    let wrong_role = work("shop", "checkout", "beta");
    let missing_cap = work("shop", "checkout", "gamma");
    let unaffordable = work("shop", "checkout", "delta");
    let zero_budget = work("shop", "checkout", "epsilon");
    let cancelled = work("shop", "checkout", "zeta");
    let completed = work("shop", "checkout", "eta");
    let live_claim = work("shop", "checkout", "theta");
    let expired_claim = work("shop", "checkout", "iota");
    let other_team = work("shop", "ops", "noise");
    let other_project = work("other", "checkout", "noise");

    api.offer(offer_for(visible.clone(), "o-alpha", "tester", &["payments.test"], 10))
        .await?;
    api.offer(offer_for(wrong_role, "o-beta", "reviewer", &["payments.test"], 10))
        .await?;
    api.offer(offer_for(missing_cap, "o-gamma", "tester", &["payments.admin"], 10))
        .await?;
    api.offer(offer_for(unaffordable, "o-delta", "tester", &["payments.test"], 25))
        .await?;
    api.offer(offer_for(zero_budget, "o-epsilon", "tester", &["payments.test"], 0))
        .await?;
    let cancelled_view = api
        .offer(offer_for(cancelled.clone(), "o-zeta", "tester", &["payments.test"], 10))
        .await?;
    api.cancel(CancelWork::offered(
        cancelled,
        NonZeroU64::new(cancelled_view.revision().unwrap()).unwrap(),
        UnixMillis::new(50),
    ))
    .await?;
    let completed_view = api
        .offer(offer_for(completed.clone(), "o-eta", "tester", &["payments.test"], 10))
        .await?;
    let completed_claim = api
        .claim(ClaimWork::new(ClaimWorkParams {
            stream: completed.clone(),
            expected_revision: NonZeroU64::new(completed_view.revision().unwrap()).unwrap(),
            caller: CallerId::new("kit").unwrap(),
            role: RoleId::new("tester").unwrap(),
            live_roles: [RoleId::new("tester").unwrap()].into(),
            capabilities: [CapabilityId::new("payments.test").unwrap()].into(),
            capacity: Budget::new(20),
            budget: Budget::new(5),
            now: UnixMillis::new(50),
            expires_at: UnixMillis::new(200),
        }))
        .await?;
    api.complete(CompleteWork::new(CompleteWorkParams {
        stream: completed,
        expected_revision: NonZeroU64::new(completed_claim.revision().unwrap()).unwrap(),
        fencing_token: completed_claim.fencing_token().unwrap(),
        caller: CallerId::new("kit").unwrap(),
        result_id: ResultId::new("done").unwrap(),
        correlation: CorrelationId::new("corr-done").unwrap(),
        evidence: EvidenceRef::new("ev-done").unwrap(),
        now: UnixMillis::new(60),
    }))
    .await?;
    let live_offered = api
        .offer(offer_for(
            live_claim.clone(),
            "o-theta",
            "tester",
            &["payments.test"],
            10,
        ))
        .await?;
    api.claim(ClaimWork::new(ClaimWorkParams {
        stream: live_claim,
        expected_revision: NonZeroU64::new(live_offered.revision().unwrap()).unwrap(),
        caller: CallerId::new("sol").unwrap(),
        role: RoleId::new("tester").unwrap(),
        live_roles: [RoleId::new("tester").unwrap()].into(),
        capabilities: [CapabilityId::new("payments.test").unwrap()].into(),
        capacity: Budget::new(20),
        budget: Budget::new(5),
        now: UnixMillis::new(50),
        expires_at: UnixMillis::new(500),
    }))
    .await?;
    let expired_offered = api
        .offer(offer_for(
            expired_claim.clone(),
            "o-iota",
            "tester",
            &["payments.test"],
            10,
        ))
        .await?;
    api.claim(ClaimWork::new(ClaimWorkParams {
        stream: expired_claim.clone(),
        expected_revision: NonZeroU64::new(expired_offered.revision().unwrap()).unwrap(),
        caller: CallerId::new("sol").unwrap(),
        role: RoleId::new("tester").unwrap(),
        live_roles: [RoleId::new("tester").unwrap()].into(),
        capabilities: [CapabilityId::new("payments.test").unwrap()].into(),
        capacity: Budget::new(20),
        budget: Budget::new(5),
        now: UnixMillis::new(50),
        expires_at: UnixMillis::new(80),
    }))
    .await?;
    api.offer(offer_for(other_team, "o-ops", "tester", &["payments.test"], 10))
        .await?;
    api.offer(offer_for(other_project, "o-other", "tester", &["payments.test"], 10))
        .await?;

    drop(api);
    let reopened = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);
    let listed = reopened.list_eligible(&grant, 100, 16).await?;
    let listed_ids: Vec<_> = listed
        .iter()
        .map(|view| view.stream.scope().task_id.as_str().to_string())
        .collect();
    assert_eq!(listed_ids, ["alpha", "iota"]);
    assert!(matches!(listed[0].phase(), WorkPhase::Offered { .. }));
    assert!(matches!(listed[1].phase(), WorkPhase::Claimed { .. }));

    assert!(
        reopened.list_eligible(&grant, 1_000, 16).await?.is_empty(),
        "expired grants expose no work"
    );
    assert!(matches!(
        reopened.list_eligible(&grant, 100, 8).await,
        Err(WorkListError::Overflow)
    ));

    let ops = RoleAssignment {
        team_id: "ops".into(),
        ..grant.clone()
    };
    assert_eq!(
        reopened
            .list_eligible(&ops, 100, 8)
            .await?
            .iter()
            .map(|view| view.stream.scope().task_id.as_str())
            .collect::<Vec<_>>(),
        ["noise"]
    );
    Ok(())
}

#[tokio::test]
async fn reserved_budget_sums_live_claims_and_shapes_eligibility() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);
    let grant = assignment(&["tester"], &["payments.test"], 20, 1_000);

    assert_eq!(api.reserved_budget(&grant, 100, 8).await?, 0);

    // All roles share one capacity. The grant used for discovery only
    // includes tester, but the live reviewer claim must still count.
    for (team, task, caller, role, budget, expiry) in [
        ("checkout", "held-a", "kit", "tester", 7, 500),
        ("checkout", "held-b", "kit", "reviewer", 5, 500),
        ("checkout", "held-sol", "sol", "tester", 9, 500),
        ("checkout", "expired", "kit", "tester", 4, 100),
        ("checkout", "done", "kit", "tester", 3, 500),
        ("checkout", "cancel", "kit", "tester", 2, 500),
        ("ops", "elsewhere", "kit", "tester", 8, 500),
        ("ops", "overflow", "kit", "tester", u64::MAX, 500),
    ] {
        let stream = work("shop", team, task);
        let offered = api
            .offer(offer_for(stream.clone(), task, role, &["payments.test"], budget))
            .await?;
        let claimed = api
            .claim(ClaimWork::new(ClaimWorkParams {
                stream: stream.clone(),
                expected_revision: NonZeroU64::new(offered.revision().ok_or("offer")?).ok_or("revision")?,
                caller: CallerId::new(caller)?,
                role: RoleId::new(role)?,
                live_roles: [RoleId::new(role)?].into(),
                capabilities: [CapabilityId::new("payments.test")?].into(),
                capacity: Budget::new(20.max(budget)),
                budget: Budget::new(budget),
                now: UnixMillis::new(50),
                expires_at: UnixMillis::new(expiry),
            }))
            .await?;
        let revision = NonZeroU64::new(claimed.revision().ok_or("claim")?).ok_or("revision")?;
        let fence = claimed.fencing_token().ok_or("fence")?;
        if task == "done" {
            api.complete(CompleteWork::new(CompleteWorkParams {
                stream,
                expected_revision: revision,
                fencing_token: fence,
                caller: CallerId::new(caller)?,
                result_id: ResultId::new("done")?,
                correlation: CorrelationId::new("corr")?,
                evidence: EvidenceRef::new("ev-done")?,
                now: UnixMillis::new(60),
            }))
            .await?;
        } else if task == "cancel" {
            api.cancel(CancelWork::claimed(
                stream,
                revision,
                fence,
                CallerId::new(caller)?,
                UnixMillis::new(60),
            ))
            .await?;
        }
    }

    let affordable = work("shop", "checkout", "affordable");
    let tight = work("shop", "checkout", "tight");
    api.offer(offer_for(affordable, "o-affordable", "tester", &["payments.test"], 8))
        .await?;
    api.offer(offer_for(tight, "o-tight", "tester", &["payments.test"], 9))
        .await?;

    drop(api);
    let reopened = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);
    assert_eq!(reopened.reserved_budget(&grant, 99, 16).await?, 16);
    assert_eq!(
        reopened.reservations(&grant, 99, 16).await?,
        WorkReservations {
            agent_units: 16,
            team_units: 25,
            team_claims: 4,
            completed_units: 3,
        }
    );
    assert_eq!(reopened.reserved_budget(&grant, 100, 16).await?, 12);
    assert_eq!(
        reopened.reservations(&grant, 100, 16).await?,
        WorkReservations {
            agent_units: 12,
            team_units: 21,
            team_claims: 3,
            completed_units: 3,
        }
    );
    assert_eq!(reopened.reserved_budget(&grant, 500, 16).await?, 0);
    assert_eq!(
        reopened.reservations(&grant, 500, 16).await?,
        WorkReservations {
            completed_units: 3,
            ..Default::default()
        }
    );
    let overflow = RoleAssignment {
        team_id: "ops".into(),
        ..grant.clone()
    };
    assert!(matches!(
        reopened.reserved_budget(&overflow, 100, 16).await,
        Err(WorkListError::Overflow)
    ));
    assert!(matches!(
        reopened.reservations(&overflow, 100, 16).await,
        Err(WorkListError::Overflow)
    ));
    assert!(matches!(
        reopened.list_eligible(&overflow, 100, 16).await,
        Err(WorkListError::Overflow)
    ));
    assert!(matches!(
        reopened
            .list_eligible_with_limits(&overflow, 100, 16, &limit(u64::MAX, u64::MAX, u64::MAX))
            .await,
        Err(WorkListError::Overflow)
    ));
    let independent = RoleAssignment {
        agent_id: "sol".into(),
        ..overflow.clone()
    };
    assert_eq!(reopened.reserved_budget(&independent, 100, 16).await?, 0);
    assert!(reopened.list_eligible(&independent, 100, 16).await?.is_empty());
    assert!(matches!(
        reopened.reservations(&independent, 100, 16).await,
        Err(WorkListError::Overflow)
    ));
    let foreign = RoleAssignment {
        tenant_id: "other".into(),
        ..grant.clone()
    };
    assert!(matches!(
        reopened.reserved_budget(&foreign, 100, 16).await,
        Err(WorkListError::InvalidScope)
    ));
    assert!(matches!(
        reopened.reservations(&foreign, 100, 16).await,
        Err(WorkListError::InvalidScope)
    ));

    let listed = reopened.list_eligible(&grant, 100, 16).await?;
    let listed_ids: Vec<_> = listed
        .iter()
        .map(|view| view.stream.scope().task_id.as_str().to_string())
        .collect();
    // Eight units remain. The claim expiring at exactly 100 becomes available again.
    assert_eq!(listed_ids, ["affordable", "expired"]);
    // Eight Team units and one claim slot remain, matching agent headroom.
    let limited = reopened
        .list_eligible_with_limits(&grant, 100, 16, &limit(29, 4, u64::MAX))
        .await?;
    assert_eq!(
        limited
            .iter()
            .map(|view| view.stream.scope().task_id.as_str().to_string())
            .collect::<Vec<_>>(),
        ["affordable", "expired"]
    );
    // Seven Team units remain: the eight-unit offer no longer fits.
    let team_tight = reopened
        .list_eligible_with_limits(&grant, 100, 16, &limit(28, 10, u64::MAX))
        .await?;
    assert_eq!(
        team_tight
            .iter()
            .map(|view| view.stream.scope().task_id.as_str().to_string())
            .collect::<Vec<_>>(),
        ["expired"]
    );
    // 21 active units plus three completed leave seven available.
    assert_eq!(
        reopened
            .list_eligible_with_limits(&grant, 100, 16, &limit(100, 10, 31))
            .await?,
        team_tight
    );
    // A Team unit ceiling at current usage freezes new claims.
    assert!(
        reopened
            .list_eligible_with_limits(&grant, 100, 16, &limit(21, 4, u64::MAX))
            .await?
            .is_empty()
    );
    // A claim-count ceiling already at the live total freezes new claims.
    assert!(
        reopened
            .list_eligible_with_limits(&grant, 100, 16, &limit(100, 3, u64::MAX))
            .await?
            .is_empty()
    );
    // Zero Team ceilings freeze admissions without changing uncapped list_eligible.
    assert!(
        reopened
            .list_eligible_with_limits(&grant, 100, 16, &limit(0, 0, u64::MAX))
            .await?
            .is_empty()
    );
    assert_eq!(
        reopened
            .list_eligible(&grant, 100, 16)
            .await?
            .iter()
            .map(|view| view.stream.scope().task_id.as_str().to_string())
            .collect::<Vec<_>>(),
        ["affordable", "expired"]
    );

    let reduced = RoleAssignment {
        roles: vec!["tester".into()],
        capabilities: vec!["payments.test".into()],
        claim_capacity: 10,
        ..grant.clone()
    };
    assert_eq!(reopened.reserved_budget(&reduced, 100, 16).await?, 12);
    assert!(
        reopened.list_eligible(&reduced, 100, 16).await?.is_empty(),
        "role/capacity changes still honor live reservations"
    );

    let other = assignment_for("sol", &["tester"], &["payments.test"], 20, 1_000);
    assert_eq!(reopened.reserved_budget(&other, 100, 16).await?, 9);
    assert_eq!(
        reopened.reservations(&other, 100, 16).await?,
        WorkReservations {
            agent_units: 9,
            team_units: 21,
            team_claims: 3,
            completed_units: 3,
        }
    );
    // Sol still has agent headroom, but the shared Team claim ceiling is already full.
    assert!(
        reopened
            .list_eligible_with_limits(&other, 100, 16, &limit(100, 3, u64::MAX))
            .await?
            .is_empty()
    );
    assert!(matches!(
        reopened.reserved_budget(&grant, 100, 4).await,
        Err(WorkListError::Overflow)
    ));
    Ok(())
}

#[tokio::test]
async fn automatic_recipient_requires_the_original_service_policy_and_correlation() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let api = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config()?).await?);
    let pin = PrivateRecipient::new(CallerId::new("kit")?, "a".repeat(64), 7)?;
    let service = "team-private-offers";
    let headers = |kind, actor, revision| {
        trogon_decider_runtime::Headers::from_entries([
            ("actor-kind", kind),
            ("actor-id", actor),
            ("policy-revision", revision),
        ])
    };
    for (task, kind, actor, revision, verified) in [
        ("operator", "user", service, "2", false),
        ("other", "service", "other", "2", false),
        ("zero", "service", service, "0", false),
        ("invalid", "service", service, "unknown", false),
        ("automatic", "service", service, "2", true),
    ] {
        let id = work("shop", "checkout", task);
        let offer = OfferWork::new(
            id.clone(),
            OfferId::new(task)?,
            RoleId::new("tester")?,
            CorrelationId::new("request")?,
            EvidenceRef::new(task)?,
            vec![],
            Budget::new(1),
        )
        .with_private_recipient(pin.clone());
        api.clone()
            .with_headers(headers(kind, actor, revision)?)
            .offer(offer)
            .await?;
        // A subsequent service event cannot turn a manual offer into an automatic one.
        api.clone()
            .with_headers(headers("service", service, "3")?)
            .cancel(CancelWork::offered(id.clone(), NonZeroU64::MIN, UnixMillis::new(50)))
            .await?;
        assert_eq!(api.automatic_recipient(&id, "other").await?, None);
        assert_eq!(
            api.automatic_recipient(&id, "request").await?,
            verified.then(|| pin.clone())
        );
    }
    Ok(())
}

#[tokio::test]
async fn has_offer_for_matches_original_correlation_across_lifecycle_and_bounds() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);

    assert!(!api.has_offer_for("shop", "checkout", "corr-manual", 8).await?);

    let live = work("shop", "checkout", "live");
    api.offer(OfferWork::new(
        live,
        OfferId::new("o-live")?,
        RoleId::new("tester")?,
        CorrelationId::new("corr-manual")?,
        EvidenceRef::new("ev-live")?,
        vec![],
        Budget::new(1),
    ))
    .await?;
    assert!(api.has_offer_for("shop", "checkout", "corr-manual", 8).await?);
    assert!(!api.has_offer_for("shop", "checkout", "corr-other", 8).await?);

    let peer = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    let private = work("shop", "checkout", "private");
    api.offer(
        OfferWork::new(
            private,
            OfferId::new("o-private")?,
            RoleId::new("tester")?,
            CorrelationId::new("corr-private")?,
            EvidenceRef::new("ev-private")?,
            vec![],
            Budget::new(1),
        )
        .with_private_recipient(PrivateRecipient::new(CallerId::new("kit")?, peer.into(), 1)?),
    )
    .await?;
    assert!(api.has_offer_for("shop", "checkout", "corr-private", 8).await?);

    let cancelled = work("shop", "checkout", "cancelled");
    let cancelled_view = api
        .offer(OfferWork::new(
            cancelled.clone(),
            OfferId::new("o-cancelled")?,
            RoleId::new("tester")?,
            CorrelationId::new("corr-cancelled")?,
            EvidenceRef::new("ev-cancelled")?,
            vec![],
            Budget::new(1),
        ))
        .await?;
    api.cancel(CancelWork::offered(
        cancelled,
        NonZeroU64::new(cancelled_view.revision().ok_or("cancel offer")?).ok_or("revision")?,
        UnixMillis::new(50),
    ))
    .await?;
    assert!(
        api.has_offer_for("shop", "checkout", "corr-cancelled", 8).await?,
        "cancelled work still carries the original offer correlation"
    );

    let completed = work("shop", "checkout", "completed");
    let completed_view = api
        .offer(OfferWork::new(
            completed.clone(),
            OfferId::new("o-completed")?,
            RoleId::new("tester")?,
            CorrelationId::new("corr-offer")?,
            EvidenceRef::new("ev-offer")?,
            vec![CapabilityId::new("payments.test")?],
            Budget::new(5),
        ))
        .await?;
    let claimed = api
        .claim(ClaimWork::new(ClaimWorkParams {
            stream: completed.clone(),
            expected_revision: NonZeroU64::new(completed_view.revision().ok_or("offer")?).ok_or("revision")?,
            caller: CallerId::new("kit")?,
            role: RoleId::new("tester")?,
            live_roles: [RoleId::new("tester")?].into(),
            capabilities: [CapabilityId::new("payments.test")?].into(),
            capacity: Budget::new(20),
            budget: Budget::new(5),
            now: UnixMillis::new(50),
            expires_at: UnixMillis::new(200),
        }))
        .await?;
    api.complete(CompleteWork::new(CompleteWorkParams {
        stream: completed,
        expected_revision: NonZeroU64::new(claimed.revision().ok_or("claim")?).ok_or("revision")?,
        fencing_token: claimed.fencing_token().ok_or("fence")?,
        caller: CallerId::new("kit")?,
        result_id: ResultId::new("done")?,
        correlation: CorrelationId::new("corr-result")?,
        evidence: EvidenceRef::new("ev-result")?,
        now: UnixMillis::new(60),
    }))
    .await?;
    assert!(api.has_offer_for("shop", "checkout", "corr-offer", 8).await?);
    assert!(
        !api.has_offer_for("shop", "checkout", "corr-result", 8).await?,
        "result correlation must not count as an original offer"
    );

    api.offer(offer_for(work("shop", "ops", "elsewhere"), "o-ops", "tester", &[], 1))
        .await?;
    assert!(
        !api.has_offer_for("shop", "ops", "corr-manual", 8).await?,
        "lookup stays inside the requested team"
    );

    // Four checkout tasks already exist. At max=4 with no match, another offer
    // cannot be added safely, so the host must fail closed.
    assert!(matches!(
        api.has_offer_for("shop", "checkout", "corr-missing", 4).await,
        Err(WorkListError::Overflow)
    ));
    assert!(!api.has_offer_for("shop", "checkout", "corr-missing", 8).await?);

    drop(api);
    let reopened = WorkApi::new(WorkJetStreamStore::open(broker.jetstream().await, &config).await?);
    let ids = BTreeSet::from(["corr-private".into(), "corr-cancelled".into(), "unassigned".into()]);
    assert_eq!(
        reopened.without_offers("shop", "checkout", ids, 8).await?,
        BTreeSet::from(["unassigned".into()])
    );
    assert!(reopened.has_offer_for("shop", "checkout", "corr-cancelled", 8).await?);
    assert!(reopened.has_offer_for("shop", "checkout", "corr-offer", 8).await?);
    assert!(reopened.has_offer_for("shop", "checkout", "corr-private", 8).await?);
    Ok(())
}
