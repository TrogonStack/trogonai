use std::num::{NonZeroU32, NonZeroU64};
use std::sync::Arc;

use trogon_nats::test_support::JetStreamTestServer;
use trogon_team::{
    AgentId, CancelJob, Dependency, JobId, JobPlan, JobScope, OpenJob, PanelDef, PanelId, PanelStatus, RequestId,
    ReviewId, StepDef, StepId, StepStatus, SubmitReview, SubmitStepResult, WorkflowError,
    WorkflowEvidenceRef as EvidenceRef, WorkflowPhase, WorkflowResultId as ResultId, WorkflowStreamId,
};
use trogon_team_nats::{WorkflowApi, WorkflowDispatchError, WorkflowJetStreamStore, WorkflowStoreConfig};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

fn stream() -> TestResult<WorkflowStreamId> {
    Ok(WorkflowStreamId::try_from(JobScope::new(
        "tenant",
        "shop",
        "checkout",
        JobId::new("r17-verify")?,
    )?)?)
}

fn config() -> TestResult<WorkflowStoreConfig> {
    Ok(WorkflowStoreConfig::new(
        trogonai_proto::teams::TenantId { value: "tenant".into() },
        NonZeroU32::new(1_048_576).ok_or("budget")?,
    )?)
}

fn plan() -> TestResult<JobPlan> {
    Ok(JobPlan::new(
        RequestId::new("req-1")?,
        vec![
            StepDef {
                id: StepId::new("fix")?,
                assignee: AgentId::new("remy")?,
                depends_on: vec![],
            },
            StepDef {
                id: StepId::new("verify")?,
                assignee: AgentId::new("kit")?,
                depends_on: vec![
                    Dependency::Step(StepId::new("fix")?),
                    Dependency::Panel(PanelId::new("reviews")?),
                ],
            },
        ],
        vec![PanelDef {
            id: PanelId::new("reviews")?,
            required_reviewers: vec![AgentId::new("ada")?, AgentId::new("sol")?],
            quorum: NonZeroU32::new(2).ok_or("zero revision or quorum")?,
            depends_on: vec![Dependency::Step(StepId::new("fix")?)],
        }],
    )?)
}

fn review(revision: u64, reviewer: &str) -> TestResult<SubmitReview> {
    Ok(SubmitReview::new(
        stream()?,
        NonZeroU64::new(revision).ok_or("zero revision")?,
        PanelId::new("reviews")?,
        AgentId::new(reviewer)?,
        ReviewId::new(format!("r-{reviewer}"))?,
        EvidenceRef::new(format!("ev-{reviewer}"))?,
    ))
}

async fn drive_to_completion(api: &WorkflowApi<WorkflowJetStreamStore>) -> TestResult {
    api.open(OpenJob::new(stream()?, plan()?)).await?;
    api.submit_result(SubmitStepResult::new(
        stream()?,
        NonZeroU64::new(2).ok_or("zero revision or quorum")?,
        StepId::new("fix")?,
        AgentId::new("remy")?,
        ResultId::new("fix-1")?,
        EvidenceRef::new("ev-fix")?,
    ))
    .await?;
    for (revision, reviewer) in [(4, "ada"), (5, "sol")] {
        api.submit_review(review(revision, reviewer)?).await?;
    }
    api.submit_result(SubmitStepResult::new(
        stream()?,
        NonZeroU64::new(8).ok_or("zero revision or quorum")?,
        StepId::new("verify")?,
        AgentId::new("kit")?,
        ResultId::new("verify-1")?,
        EvidenceRef::new("ev-verify")?,
    ))
    .await?;
    Ok(())
}

fn assert_preserved_completion_evidence(view: &trogon_team_nats::WorkflowView) -> TestResult {
    assert!(view.snapshot.is_completed());
    assert_eq!(view.revision(), Some(9));
    let WorkflowPhase::Open { steps, panels, .. } = view.phase() else {
        return Err("expected open completed workflow".into());
    };
    assert!(matches!(
        steps.get(&StepId::new("fix")?),
        Some(StepStatus::Completed {
            result_id,
            evidence,
            ..
        }) if result_id.as_str() == "fix-1" && evidence.as_str() == "ev-fix"
    ));
    assert!(matches!(
        steps.get(&StepId::new("verify")?),
        Some(StepStatus::Completed {
            result_id,
            evidence,
            ..
        }) if result_id.as_str() == "verify-1" && evidence.as_str() == "ev-verify"
    ));
    let Some(PanelStatus::Satisfied { reviews }) = panels.get(&PanelId::new("reviews")?) else {
        return Err("expected satisfied reviews panel".into());
    };
    assert_eq!(
        reviews
            .get(&AgentId::new("ada")?)
            .ok_or("missing reviewer")?
            .evidence
            .as_str(),
        "ev-ada"
    );
    assert_eq!(
        reviews
            .get(&AgentId::new("sol")?)
            .ok_or("missing reviewer")?
            .evidence
            .as_str(),
        "ev-sol"
    );
    Ok(())
}

#[tokio::test]
async fn durable_pipeline_survives_reopen_and_fences_duplicate_results() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = WorkflowApi::new(WorkflowJetStreamStore::open(broker.jetstream().await, &config).await?);

    let opened = api.open(OpenJob::new(stream()?, plan()?)).await?;
    assert_eq!(opened.revision(), Some(2));
    assert_eq!(api.open(OpenJob::new(stream()?, plan()?)).await?.revision(), Some(2));

    let left = api.clone();
    let right = api.clone();
    let (first, second) = tokio::join!(
        left.submit_result(SubmitStepResult::new(
            stream()?,
            NonZeroU64::new(2).ok_or("zero revision or quorum")?,
            StepId::new("fix")?,
            AgentId::new("remy")?,
            ResultId::new("fix-1")?,
            EvidenceRef::new("ev-fix")?,
        )),
        right.submit_result(SubmitStepResult::new(
            stream()?,
            NonZeroU64::new(2).ok_or("zero revision or quorum")?,
            StepId::new("fix")?,
            AgentId::new("remy")?,
            ResultId::new("fix-race")?,
            EvidenceRef::new("ev-race")?,
        ))
    );
    let mut outcomes = [first, second];
    outcomes.sort_by_key(|result| match result {
        Ok(_) => 0,
        Err(WorkflowDispatchError::Conflict) => 1,
        Err(_) => 2,
    });
    let fixed = outcomes[0].as_ref().map_err(|_| "one result must win")?;
    assert!(matches!(
        outcomes[1],
        Err(WorkflowDispatchError::Conflict | WorkflowDispatchError::Decide(WorkflowError::DuplicateResult))
    ));
    assert_eq!(fixed.revision(), Some(4));

    let after_ada = api.submit_review(review(4, "ada")?).await?;
    assert_eq!(after_ada.revision(), Some(5));

    drop(api);
    let recovered = WorkflowApi::new(WorkflowJetStreamStore::open(broker.jetstream().await, &config).await?);
    let live = recovered.get(&stream()?).await?;
    assert_eq!(live.revision(), Some(5));

    let satisfied = recovered.submit_review(review(5, "sol")?).await?;
    assert_eq!(satisfied.revision(), Some(8));
    let WorkflowPhase::Open { steps, panels, .. } = satisfied.phase() else {
        return Err("expected open workflow".into());
    };
    assert!(matches!(
        panels.get(&PanelId::new("reviews")?),
        Some(PanelStatus::Satisfied { .. })
    ));
    assert!(matches!(steps.get(&StepId::new("verify")?), Some(StepStatus::Active)));
    assert!(!satisfied.snapshot.is_completed());

    let cancelled = recovered
        .cancel(CancelJob::new(
            stream()?,
            NonZeroU64::new(8).ok_or("zero revision or quorum")?,
        ))
        .await?;
    assert!(matches!(cancelled.phase(), WorkflowPhase::Cancelled { .. }));
    assert!(!cancelled.snapshot.is_completed());
    Ok(())
}

#[tokio::test]
async fn durable_completed_job_survives_reopen_retries_exact_result_and_rejects_cancel() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = WorkflowApi::new(WorkflowJetStreamStore::open(broker.jetstream().await, &config).await?);
    drive_to_completion(&api).await?;

    let done = api.get(&stream()?).await?;
    assert_preserved_completion_evidence(&done)?;

    drop(api);
    let recovered = WorkflowApi::new(WorkflowJetStreamStore::open(broker.jetstream().await, &config).await?);
    let live = recovered.get(&stream()?).await?;
    assert_preserved_completion_evidence(&live)?;

    assert_eq!(
        recovered
            .submit_result(SubmitStepResult::new(
                stream()?,
                NonZeroU64::new(8).ok_or("zero revision")?,
                StepId::new("verify")?,
                AgentId::new("kit")?,
                ResultId::new("verify-1")?,
                EvidenceRef::new("ev-verify")?,
            ))
            .await?
            .revision(),
        Some(9)
    );
    assert_eq!(
        recovered
            .submit_result(SubmitStepResult::new(
                stream()?,
                NonZeroU64::new(9).ok_or("zero revision or quorum")?,
                StepId::new("verify")?,
                AgentId::new("kit")?,
                ResultId::new("other")?,
                EvidenceRef::new("ev-other")?,
            ))
            .await,
        Err(WorkflowDispatchError::Decide(WorkflowError::DuplicateResult))
    );

    assert_eq!(
        recovered
            .cancel(CancelJob::new(
                stream()?,
                NonZeroU64::new(9).ok_or("zero revision or quorum")?
            ))
            .await,
        Err(WorkflowDispatchError::Decide(WorkflowError::Completed))
    );

    let after_cancel = recovered.get(&stream()?).await?;
    assert_preserved_completion_evidence(&after_cancel)?;
    assert!(matches!(after_cancel.phase(), WorkflowPhase::Open { .. }));
    Ok(())
}

#[tokio::test]
async fn opaque_job_scopes_stay_independent_across_reopen() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = Arc::new(WorkflowApi::new(
        WorkflowJetStreamStore::open(broker.jetstream().await, &config).await?,
    ));
    for job in ["a:b", "a", "verify"] {
        let id = WorkflowStreamId::try_from(JobScope::new("tenant", "shop", "checkout", JobId::new(job)?)?)?;
        let view = api
            .open(OpenJob::new(
                id.clone(),
                JobPlan::new(
                    RequestId::new(format!("req-{job}"))?,
                    vec![StepDef {
                        id: StepId::new("only")?,
                        assignee: AgentId::new("remy")?,
                        depends_on: vec![],
                    }],
                    vec![],
                )?,
            ))
            .await?;
        assert_eq!(view.stream, id);
        assert_eq!(view.revision(), Some(2));
    }
    drop(api);
    let reopened = WorkflowApi::new(WorkflowJetStreamStore::open(broker.jetstream().await, &config).await?);
    let kept = reopened
        .get(&WorkflowStreamId::try_from(JobScope::new(
            "tenant",
            "shop",
            "checkout",
            JobId::new("a:b")?,
        )?)?)
        .await?;
    assert_eq!(kept.revision(), Some(2));
    Ok(())
}
