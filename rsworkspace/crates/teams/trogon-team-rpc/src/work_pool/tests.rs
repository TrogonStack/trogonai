mod paging_tests;
use std::sync::Mutex;

use async_trait::async_trait;
use trogonai_proto::peers::v1alpha1::AttachmentRef;
use trogonai_proto::teams::{
    ClaimPrivateWorkRequest, ClaimPrivateWorkResponse, ClaimWorkRequest, ClaimWorkResponse, EligibleWork,
    ListEligibleWorkRequest, ListEligibleWorkResponse, ProjectId, TeamId, WorkView,
};

use super::{
    ClaimNextError, MAX_CLAIM_ATTEMPTS, OfferKind, PoolFault, WorkPoolRpc, assignment_from_claim,
    claim_next_for_role_with,
};

fn project() -> ProjectId {
    ProjectId { value: "proj".into() }
}

fn team() -> TeamId {
    TeamId {
        value: Some("team".into()),
    }
}

fn attachment() -> AttachmentRef {
    AttachmentRef {
        peer_id: Some("peer-1".into()),
        connector_id: Some("connector-1".into()),
        generation: Some(7),
    }
}

fn offer(task_id: &str, revision: u64, role_id: &str, offer_budget: u64) -> EligibleWork {
    EligibleWork {
        task_id: Some(task_id.into()),
        revision: Some(revision),
        role_id: Some(role_id.into()),
        offer_budget: Some(offer_budget),
        ..Default::default()
    }
}

fn private_offer(task_id: &str, revision: u64, role_id: &str, offer_budget: u64) -> EligibleWork {
    EligibleWork {
        private_request_ready: Some(true),
        ..offer(task_id, revision, role_id, offer_budget)
    }
}

fn claimed(task_id: &str, revision: u64, budget: u64) -> ClaimWorkResponse {
    ClaimWorkResponse {
        work: WorkView {
            task_id: Some(task_id.into()),
            revision: Some(revision),
            status: Some("claimed".into()),
            correlation_id: Some("request-1".into()),
            role_id: Some("builder".into()),
            holder_id: Some("agent".into()),
            acting_agent_id: Some("agent".into()),
            offer_budget: Some(budget),
            claim_budget: Some(budget),
            fencing_token: Some(1),
            claim_expires_at_ms: Some(42),
            ..Default::default()
        }
        .into(),
    }
}

fn private_claimed(task_id: &str, revision: u64, budget: u64) -> ClaimPrivateWorkResponse {
    ClaimPrivateWorkResponse {
        work: claimed(task_id, revision, budget).work,
    }
}

#[derive(Debug, Clone)]
enum RecordedClaim {
    Work(ClaimWorkRequest),
    Private(ClaimPrivateWorkRequest),
}

struct ScriptedPool {
    pages: Mutex<std::collections::VecDeque<ListEligibleWorkResponse>>,
    offers: Mutex<Result<Vec<EligibleWork>, PoolFault>>,
    work_claims: Mutex<Vec<Result<ClaimWorkResponse, PoolFault>>>,
    private_claims: Mutex<Vec<Result<ClaimPrivateWorkResponse, PoolFault>>>,
    recorded: Mutex<Vec<RecordedClaim>>,
    list_calls: Mutex<Vec<ListEligibleWorkRequest>>,
}

impl Default for ScriptedPool {
    fn default() -> Self {
        Self {
            pages: Mutex::default(),
            offers: Mutex::new(Ok(Vec::new())),
            work_claims: Mutex::new(Vec::new()),
            private_claims: Mutex::new(Vec::new()),
            recorded: Mutex::new(Vec::new()),
            list_calls: Mutex::default(),
        }
    }
}

impl ScriptedPool {
    fn with_offers(offers: Vec<EligibleWork>) -> Self {
        Self {
            offers: Mutex::new(Ok(offers)),
            ..Self::default()
        }
    }

    fn push_claim(&self, outcome: Result<ClaimWorkResponse, PoolFault>) {
        self.work_claims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(outcome);
    }

    fn push_private_claim(&self, outcome: Result<ClaimPrivateWorkResponse, PoolFault>) {
        self.private_claims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(outcome);
    }

    fn claim_count(&self) -> usize {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    fn list_count(&self) -> usize {
        self.list_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    fn recorded(&self) -> Vec<RecordedClaim> {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn claim_budgets(&self) -> Vec<Option<u64>> {
        self.recorded()
            .into_iter()
            .map(|call| match call {
                RecordedClaim::Work(request) => request.budget,
                RecordedClaim::Private(request) => request.claim.as_option().and_then(|claim| claim.budget),
            })
            .collect()
    }

    fn claim_task_ids(&self) -> Vec<Option<String>> {
        self.recorded()
            .into_iter()
            .map(|call| match call {
                RecordedClaim::Work(request) => request.task_id,
                RecordedClaim::Private(request) => request.claim.as_option().and_then(|claim| claim.task_id.clone()),
            })
            .collect()
    }

    fn work_claim_count(&self) -> usize {
        self.recorded()
            .iter()
            .filter(|call| matches!(call, RecordedClaim::Work(_)))
            .count()
    }

    fn private_claim_count(&self) -> usize {
        self.recorded()
            .iter()
            .filter(|call| matches!(call, RecordedClaim::Private(_)))
            .count()
    }
}

#[async_trait]
impl WorkPoolRpc for ScriptedPool {
    async fn list_page(&self, request: &ListEligibleWorkRequest) -> Result<ListEligibleWorkResponse, PoolFault> {
        assert_eq!(request.page_size, Some(128));
        self.list_calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(request.clone());
        if let Some(page) = self
            .pages
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .pop_front()
        {
            return Ok(page);
        }
        self.offers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .map(|offers| ListEligibleWorkResponse {
                offers,
                next_after_task_id: None,
            })
    }

    async fn claim_work(&self, request: ClaimWorkRequest) -> Result<ClaimWorkResponse, PoolFault> {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedClaim::Work(request));
        let mut claims = self
            .work_claims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if claims.is_empty() {
            return Err(PoolFault::Failed);
        }
        claims.remove(0)
    }

    async fn claim_private_work(
        &self,
        request: ClaimPrivateWorkRequest,
    ) -> Result<ClaimPrivateWorkResponse, PoolFault> {
        self.recorded
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(RecordedClaim::Private(request));
        let mut claims = self
            .private_claims
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if claims.is_empty() {
            return Err(PoolFault::Failed);
        }
        claims.remove(0)
    }
}

async fn run(pool: &ScriptedPool, role_id: &str, maximum_budget: u64) -> Result<Option<WorkView>, ClaimNextError> {
    claim_next_for_role_with(
        pool,
        project(),
        team(),
        role_id,
        maximum_budget,
        OfferKind::Any,
        async || Ok(()),
    )
    .await
}

async fn run_private(
    pool: &ScriptedPool,
    role_id: &str,
    maximum_budget: u64,
) -> Result<Option<WorkView>, ClaimNextError> {
    let attachment = attachment();
    claim_next_for_role_with(
        pool,
        project(),
        team(),
        role_id,
        maximum_budget,
        OfferKind::PrivateReady {
            attachment: &attachment,
        },
        async || Ok(()),
    )
    .await
}

#[tokio::test]
async fn returns_no_work_when_discovery_is_empty() {
    let pool = ScriptedPool::with_offers(Vec::new());
    assert_eq!(run(&pool, "builder", 10).await, Ok(None));
    assert_eq!(pool.list_count(), 1);
    assert_eq!(pool.claim_count(), 0);
}

#[tokio::test]
async fn claims_the_first_matching_offer_with_full_budget() {
    let pool = ScriptedPool::with_offers(vec![
        offer("other", 1, "reviewer", 3),
        offer("task-a", 2, "builder", 7),
        offer("task-b", 3, "builder", 4),
    ]);
    pool.push_claim(Ok(claimed("task-a", 3, 7)));

    let result = run(&pool, "builder", 10).await;
    assert!(matches!(
        result,
        Ok(Some(work)) if work.task_id.as_deref() == Some("task-a")
    ));
    assert_eq!(pool.list_count(), 1);
    assert_eq!(pool.claim_count(), 1);
    assert_eq!(pool.work_claim_count(), 1);
    assert_eq!(pool.private_claim_count(), 0);
    assert_eq!(pool.claim_budgets(), vec![Some(7)]);
    assert_eq!(pool.claim_task_ids(), vec![Some("task-a".into())]);
}

#[tokio::test]
async fn skips_offers_above_the_caller_budget_bound() {
    let pool = ScriptedPool::with_offers(vec![offer("big", 1, "builder", 11), offer("fits", 2, "builder", 5)]);
    pool.push_claim(Ok(claimed("fits", 3, 5)));

    let result = run(&pool, "builder", 10).await;
    assert!(matches!(
        result,
        Ok(Some(work)) if work.task_id.as_deref() == Some("fits")
    ));
    assert_eq!(pool.claim_task_ids(), vec![Some("fits".into())]);
    assert_eq!(pool.claim_budgets(), vec![Some(5)]);
}

#[tokio::test]
async fn moves_to_the_next_candidate_only_after_a_definite_conflict() {
    let pool = ScriptedPool::with_offers(vec![offer("first", 1, "builder", 2), offer("second", 2, "builder", 2)]);
    pool.push_claim(Err(PoolFault::Conflict));
    pool.push_claim(Ok(claimed("second", 3, 2)));

    let result = run(&pool, "builder", 10).await;
    assert!(matches!(
        result,
        Ok(Some(work)) if work.task_id.as_deref() == Some("second")
    ));
    assert_eq!(pool.list_count(), 1);
    assert_eq!(pool.claim_task_ids(), vec![Some("first".into()), Some("second".into())]);
}

#[tokio::test]
async fn fails_closed_on_claim_timeout_without_a_second_attempt() {
    let pool = ScriptedPool::with_offers(vec![offer("lost", 1, "builder", 2), offer("next", 2, "builder", 2)]);
    pool.push_claim(Err(PoolFault::TimedOut));
    pool.push_claim(Ok(claimed("next", 3, 2)));

    assert_eq!(
        run(&pool, "builder", 10).await,
        Err(ClaimNextError::ClaimTimedOut { task_id: "lost".into() })
    );
    assert_eq!(pool.claim_count(), 1);
    assert_eq!(pool.list_count(), 1);
}

#[tokio::test]
async fn fails_closed_on_ambiguous_claim_outcome_with_task_identity() {
    let pool = ScriptedPool::with_offers(vec![offer("maybe", 4, "builder", 1), offer("next", 5, "builder", 1)]);
    pool.push_claim(Err(PoolFault::Ambiguous));

    assert_eq!(
        run(&pool, "builder", 10).await,
        Err(ClaimNextError::ClaimAmbiguous {
            task_id: "maybe".into(),
        })
    );
    assert_eq!(pool.claim_count(), 1);
}

#[tokio::test]
async fn fails_closed_on_authorization_denial() {
    let pool = ScriptedPool::with_offers(vec![offer("secret", 1, "builder", 1)]);
    pool.push_claim(Err(PoolFault::Denied));

    assert_eq!(
        run(&pool, "builder", 10).await,
        Err(ClaimNextError::ClaimDenied {
            task_id: "secret".into(),
        })
    );
}

#[tokio::test]
async fn fails_closed_when_discovery_is_denied() {
    let pool = ScriptedPool {
        offers: Mutex::new(Err(PoolFault::Denied)),
        ..ScriptedPool::default()
    };
    assert_eq!(run(&pool, "builder", 10).await, Err(ClaimNextError::DiscoveryDenied));
    assert_eq!(pool.claim_count(), 0);
}

#[tokio::test]
async fn fails_closed_on_corrupt_matching_offer() {
    let pool = ScriptedPool::with_offers(vec![EligibleWork {
        task_id: Some("broken".into()),
        revision: None,
        role_id: Some("builder".into()),
        offer_budget: Some(3),
        ..Default::default()
    }]);

    assert_eq!(
        run(&pool, "builder", 10).await,
        Err(ClaimNextError::OfferCorrupt {
            task_id: "broken".into(),
        })
    );
    assert_eq!(pool.claim_count(), 0);
}

#[tokio::test]
async fn fails_closed_when_claim_response_lacks_work() {
    let pool = ScriptedPool::with_offers(vec![offer("empty", 1, "builder", 1)]);
    pool.push_claim(Ok(ClaimWorkResponse {
        work: Default::default(),
    }));

    assert_eq!(
        run(&pool, "builder", 10).await,
        Err(ClaimNextError::ClaimCorrupt {
            task_id: "empty".into(),
        })
    );
}

#[tokio::test]
async fn fails_closed_when_claim_transport_reports_corruption() {
    let pool = ScriptedPool::with_offers(vec![offer("garbled", 1, "builder", 1)]);
    pool.push_claim(Err(PoolFault::Corrupt));

    assert_eq!(
        run(&pool, "builder", 10).await,
        Err(ClaimNextError::ClaimCorrupt {
            task_id: "garbled".into(),
        })
    );
}

#[tokio::test]
async fn fails_closed_when_discovery_reports_corruption() {
    let pool = ScriptedPool {
        offers: Mutex::new(Err(PoolFault::Corrupt)),
        ..ScriptedPool::default()
    };
    assert_eq!(run(&pool, "builder", 10).await, Err(ClaimNextError::DiscoveryCorrupt));
}

#[tokio::test]
async fn scans_once_and_caps_claim_attempts_at_eight() {
    let offers = (1..=12)
        .map(|index| offer(&format!("task-{index:02}"), index, "builder", 1))
        .collect();
    let pool = ScriptedPool::with_offers(offers);
    for _ in 0..MAX_CLAIM_ATTEMPTS {
        pool.push_claim(Err(PoolFault::Conflict));
    }

    assert_eq!(run(&pool, "builder", 10).await, Ok(None));
    assert_eq!(pool.list_count(), 1);
    assert_eq!(pool.claim_count(), MAX_CLAIM_ATTEMPTS);
    assert_eq!(pool.work_claim_count(), MAX_CLAIM_ATTEMPTS);
    assert_eq!(
        pool.claim_task_ids(),
        (1..=8)
            .map(|index| Some(format!("task-{index:02}")))
            .collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn returns_no_work_after_only_conflicts() {
    let pool = ScriptedPool::with_offers(vec![offer("gone", 1, "builder", 1)]);
    pool.push_claim(Err(PoolFault::Conflict));
    assert_eq!(run(&pool, "builder", 10).await, Ok(None));
}

#[tokio::test]
async fn never_follows_an_inconsistent_success_with_another_claim() {
    let mut foreign = claimed("first", 2, 3).work.into_option().unwrap_or_default();
    let mut unconfirmed = foreign.clone();
    unconfirmed.acting_agent_id = None;
    foreign.holder_id = Some("other".into());
    for response in [
        claimed("unexpected", 2, 3),
        claimed("first", 2, 4),
        claimed("first", 1, 3),
        ClaimWorkResponse { work: foreign.into() },
        ClaimWorkResponse {
            work: unconfirmed.into(),
        },
    ] {
        let pool = ScriptedPool::with_offers(vec![offer("first", 1, "builder", 3), offer("second", 1, "builder", 3)]);
        pool.push_claim(Ok(response));
        assert_eq!(
            run(&pool, "builder", 3).await,
            Err(ClaimNextError::ClaimCorrupt {
                task_id: "first".into()
            })
        );
        assert_eq!(pool.claim_count(), 1);
        assert_eq!(pool.work_claim_count(), 1);
    }
}

#[tokio::test]
async fn zero_budget_offer_never_reaches_claim() {
    let pool = ScriptedPool::with_offers(vec![offer("first", 1, "builder", 0)]);
    assert_eq!(
        run(&pool, "builder", 3).await,
        Err(ClaimNextError::OfferCorrupt {
            task_id: "first".into()
        })
    );
    assert_eq!(pool.claim_count(), 0);
}

#[tokio::test]
async fn waiting_stops_on_uncertain_claim_or_lost_authority() {
    for failure in [
        ClaimNextError::ClaimTimedOut {
            task_id: "review".into(),
        },
        ClaimNextError::DiscoveryDenied,
    ] {
        let mut calls = 0;
        let result = super::poll_until_claim(std::time::Duration::from_secs(5), async || {
            calls += 1;
            Err(failure.clone())
        })
        .await;
        assert_eq!(result, Err(failure));
        assert_eq!(calls, 1);
    }
}

#[tokio::test]
async fn zero_wait_scans_once_and_keeps_a_claim_returned_after_the_deadline() {
    let mut calls = 0;
    let empty = super::poll_until_claim(std::time::Duration::ZERO, async || {
        calls += 1;
        Ok(None)
    })
    .await;
    assert_eq!(empty, Ok(None));
    assert_eq!(calls, 1);
    let result = super::poll_until_claim(std::time::Duration::from_millis(1), async || {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        Ok(claimed("review", 2, 3).work.into_option())
    })
    .await;
    assert_eq!(result, Ok(claimed("review", 2, 3).work.into_option()));
}

#[tokio::test]
async fn private_ready_skips_offers_that_are_not_marked_ready() {
    let pool = ScriptedPool::with_offers(vec![
        offer("plain", 1, "builder", 2),
        EligibleWork {
            private_request_ready: Some(false),
            ..offer("quiet", 2, "builder", 2)
        },
        private_offer("ready", 3, "builder", 2),
    ]);
    pool.push_private_claim(Ok(private_claimed("ready", 4, 2)));

    let result = run_private(&pool, "builder", 10).await;
    assert!(matches!(
        result,
        Ok(Some(work)) if work.task_id.as_deref() == Some("ready")
    ));
    assert_eq!(pool.claim_task_ids(), vec![Some("ready".into())]);
    assert_eq!(pool.private_claim_count(), 1);
    assert_eq!(pool.work_claim_count(), 0);
}

#[tokio::test]
async fn ordinary_claim_skips_bound_tasks_even_when_the_inbox_is_ready() {
    let pool = ScriptedPool::with_offers(vec![
        EligibleWork {
            private_only: Some(true),
            ..private_offer("bound", 1, "builder", 2)
        },
        offer("plain", 1, "builder", 2),
    ]);
    pool.push_claim(Ok(claimed("plain", 2, 2)));

    let result = run(&pool, "builder", 10).await;
    assert!(matches!(
        result,
        Ok(Some(work)) if work.task_id.as_deref() == Some("plain")
    ));
    assert_eq!(pool.work_claim_count(), 1);
    assert_eq!(pool.private_claim_count(), 0);
}

#[tokio::test]
async fn private_ready_claims_only_the_first_ready_candidate() {
    let pool = ScriptedPool::with_offers(vec![
        private_offer("first", 1, "builder", 2),
        private_offer("second", 2, "builder", 2),
    ]);
    pool.push_private_claim(Ok(private_claimed("first", 2, 2)));

    let result = run_private(&pool, "builder", 10).await;
    assert!(matches!(
        result,
        Ok(Some(work)) if work.task_id.as_deref() == Some("first")
    ));
    assert_eq!(pool.claim_count(), 1);
    assert_eq!(pool.private_claim_count(), 1);
}

#[tokio::test]
async fn private_claim_sends_exact_attachment_and_never_claim_work() {
    let pool = ScriptedPool::with_offers(vec![private_offer("ready", 3, "builder", 2)]);
    pool.push_private_claim(Ok(private_claimed("ready", 4, 2)));
    pool.push_claim(Ok(claimed("ready", 4, 2)));

    assert!(run_private(&pool, "builder", 10).await.is_ok());
    assert_eq!(pool.private_claim_count(), 1);
    assert_eq!(pool.work_claim_count(), 0);
    let recorded = pool.recorded();
    let expected = ClaimPrivateWorkRequest {
        peer_id: Some("peer-1".into()),
        connector_id: Some("connector-1".into()),
        generation: Some(7),
        claim: ClaimWorkRequest {
            project_id: project().into(),
            team_id: team().into(),
            task_id: Some("ready".into()),
            expected_revision: Some(3),
            role_id: Some("builder".into()),
            budget: Some(2),
        }
        .into(),
    };
    assert!(matches!(recorded.as_slice(), [RecordedClaim::Private(request)] if request == &expected));
}

#[tokio::test]
async fn private_claim_failure_never_falls_back_to_claim_work() {
    let pool = ScriptedPool::with_offers(vec![
        private_offer("lost", 1, "builder", 2),
        private_offer("next", 2, "builder", 2),
    ]);
    pool.push_private_claim(Err(PoolFault::TimedOut));
    pool.push_claim(Ok(claimed("lost", 2, 2)));
    pool.push_private_claim(Ok(private_claimed("next", 3, 2)));

    assert_eq!(
        run_private(&pool, "builder", 10).await,
        Err(ClaimNextError::ClaimTimedOut { task_id: "lost".into() })
    );
    assert_eq!(pool.private_claim_count(), 1);
    assert_eq!(pool.work_claim_count(), 0);
    assert_eq!(pool.claim_count(), 1);
}

#[tokio::test]
async fn private_conflicts_keep_budget_without_duplicate_retries() {
    let pool = ScriptedPool::with_offers(vec![
        private_offer("first", 1, "builder", 2),
        private_offer("second", 2, "builder", 2),
        private_offer("third", 3, "builder", 2),
    ]);
    pool.push_private_claim(Err(PoolFault::Conflict));
    pool.push_private_claim(Ok(private_claimed("second", 3, 2)));
    pool.push_claim(Ok(claimed("first", 2, 2)));

    let result = run_private(&pool, "builder", 10).await;
    assert!(matches!(
        result,
        Ok(Some(work)) if work.task_id.as_deref() == Some("second")
    ));
    assert_eq!(pool.private_claim_count(), 2);
    assert_eq!(pool.work_claim_count(), 0);
    assert_eq!(pool.claim_task_ids(), vec![Some("first".into()), Some("second".into())]);
}

#[tokio::test]
async fn private_conflict_cap_stops_without_extra_attempts() {
    let offers = (1..=12)
        .map(|index| private_offer(&format!("task-{index:02}"), index, "builder", 1))
        .collect();
    let pool = ScriptedPool::with_offers(offers);
    for _ in 0..MAX_CLAIM_ATTEMPTS {
        pool.push_private_claim(Err(PoolFault::Conflict));
    }
    pool.push_claim(Ok(claimed("task-01", 2, 1)));

    assert_eq!(run_private(&pool, "builder", 10).await, Ok(None));
    assert_eq!(pool.private_claim_count(), MAX_CLAIM_ATTEMPTS);
    assert_eq!(pool.work_claim_count(), 0);
    assert_eq!(pool.claim_count(), MAX_CLAIM_ATTEMPTS);
}

#[tokio::test]
async fn incomplete_attachment_fails_closed_without_any_claim_rpc() {
    let pool = ScriptedPool::with_offers(vec![private_offer("ready", 1, "builder", 2)]);
    pool.push_private_claim(Ok(private_claimed("ready", 2, 2)));
    pool.push_claim(Ok(claimed("ready", 2, 2)));
    let attachment = AttachmentRef {
        peer_id: Some("peer-1".into()),
        connector_id: None,
        generation: Some(7),
    };
    let result = claim_next_for_role_with(
        &pool,
        project(),
        team(),
        "builder",
        10,
        OfferKind::PrivateReady {
            attachment: &attachment,
        },
        async || Ok(()),
    )
    .await;
    assert_eq!(
        result,
        Err(ClaimNextError::ClaimCorrupt {
            task_id: "ready".into()
        })
    );
    assert_eq!(pool.claim_count(), 0);
}

#[test]
fn assignment_from_claim_requires_an_explicit_non_zero_fence() {
    let work = claimed("task-a", 2, 3).work.into_option().unwrap_or_default();
    assert!(matches!(
        assignment_from_claim(project(), team(), &work),
        Ok(held)
            if held.task.task_id.as_deref() == Some("task-a")
                && held.revision.get() == 2
                && held.fencing_token.get() == 1
    ));

    let mut missing_id = work.clone();
    missing_id.correlation_id = None;
    assert!(assignment_from_claim(project(), team(), &missing_id).is_err());

    let mut missing_fence = work.clone();
    missing_fence.fencing_token = None;
    assert!(matches!(
        assignment_from_claim(project(), team(), &missing_fence),
        Err(ClaimNextError::ClaimCorrupt { task_id }) if task_id == "task-a"
    ));

    let mut zero_fence = work.clone();
    zero_fence.fencing_token = Some(0);
    assert!(matches!(
        assignment_from_claim(project(), team(), &zero_fence),
        Err(ClaimNextError::ClaimCorrupt { task_id }) if task_id == "task-a"
    ));
}
