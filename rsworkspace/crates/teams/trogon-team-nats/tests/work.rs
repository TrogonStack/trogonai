#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{
    Budget, CallerId, CapabilityId, ClaimWork, ClaimWorkParams, CompleteWork, CompleteWorkParams, CorrelationId,
    EvidenceRef, FencingToken, OfferId, OfferWork, ResultId, RoleId, TaskId, UnixMillis, WorkError, WorkPhase,
    WorkScope, WorkStreamId,
};
use trogon_team_nats::{WorkApi, WorkDispatchError, WorkJetStreamStore, WorkStoreConfig};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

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
