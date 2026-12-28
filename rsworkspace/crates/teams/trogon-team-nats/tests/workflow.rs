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

fn stream() -> WorkflowStreamId {
    WorkflowStreamId::try_from(JobScope::new("tenant", "shop", "checkout", JobId::new("r17-verify").unwrap()).unwrap())
        .unwrap()
}

fn config() -> TestResult<WorkflowStoreConfig> {
    Ok(WorkflowStoreConfig::new(
        trogonai_proto::teams::TenantId { value: "tenant".into() },
        NonZeroU32::new(1_048_576).ok_or("budget")?,
    )?)
}

fn plan() -> JobPlan {
    JobPlan::new(
        RequestId::new("req-1").unwrap(),
        vec![
            StepDef {
                id: StepId::new("fix").unwrap(),
                assignee: AgentId::new("remy").unwrap(),
                depends_on: vec![],
            },
            StepDef {
                id: StepId::new("verify").unwrap(),
                assignee: AgentId::new("kit").unwrap(),
                depends_on: vec![
                    Dependency::Step(StepId::new("fix").unwrap()),
                    Dependency::Panel(PanelId::new("reviews").unwrap()),
                ],
            },
        ],
        vec![PanelDef {
            id: PanelId::new("reviews").unwrap(),
            required_reviewers: vec![AgentId::new("ada").unwrap(), AgentId::new("sol").unwrap()],
            quorum: NonZeroU32::new(2).unwrap(),
            depends_on: vec![Dependency::Step(StepId::new("fix").unwrap())],
        }],
    )
    .unwrap()
}

#[tokio::test]
async fn durable_pipeline_survives_reopen_and_fences_duplicate_results() -> TestResult {
    let broker = JetStreamTestServer::start_with_atomic_batches().await;
    let config = config()?;
    let api = WorkflowApi::new(WorkflowJetStreamStore::open(broker.jetstream().await, &config).await?);

    let opened = api.open(OpenJob::new(stream(), plan())).await?;
    assert_eq!(opened.revision(), Some(2));
    assert_eq!(api.open(OpenJob::new(stream(), plan())).await?.revision(), Some(2));

    let left = api.clone();
    let right = api.clone();
    let (first, second) = tokio::join!(
        left.submit_result(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(2).unwrap(),
            StepId::new("fix").unwrap(),
            AgentId::new("remy").unwrap(),
            ResultId::new("fix-1").unwrap(),
            EvidenceRef::new("ev-fix").unwrap(),
        )),
        right.submit_result(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(2).unwrap(),
            StepId::new("fix").unwrap(),
            AgentId::new("remy").unwrap(),
            ResultId::new("fix-race").unwrap(),
            EvidenceRef::new("ev-race").unwrap(),
        ))
    );
    let mut outcomes = [first, second];
    outcomes.sort_by_key(|result| match result {
        Ok(_) => 0,
        Err(WorkflowDispatchError::Conflict) => 1,
        Err(_) => 2,
    });
    let fixed = outcomes[0].as_ref().expect("one result must win");
    assert!(matches!(
        outcomes[1],
        Err(WorkflowDispatchError::Conflict | WorkflowDispatchError::Decide(WorkflowError::DuplicateResult))
    ));
    assert_eq!(fixed.revision(), Some(4));

    let after_ada = api
        .submit_review(SubmitReview::new(
            stream(),
            NonZeroU64::new(4).unwrap(),
            PanelId::new("reviews").unwrap(),
            AgentId::new("ada").unwrap(),
            ReviewId::new("r-ada").unwrap(),
            EvidenceRef::new("ev-ada").unwrap(),
        ))
        .await?;
    assert_eq!(after_ada.revision(), Some(5));

    drop(api);
    let recovered = WorkflowApi::new(WorkflowJetStreamStore::open(broker.jetstream().await, &config).await?);
    let live = recovered.get(&stream()).await?;
    assert_eq!(live.revision(), Some(5));

    let satisfied = recovered
        .submit_review(SubmitReview::new(
            stream(),
            NonZeroU64::new(5).unwrap(),
            PanelId::new("reviews").unwrap(),
            AgentId::new("sol").unwrap(),
            ReviewId::new("r-sol").unwrap(),
            EvidenceRef::new("ev-sol").unwrap(),
        ))
        .await?;
    assert_eq!(satisfied.revision(), Some(8));
    let WorkflowPhase::Open { steps, panels, .. } = satisfied.phase() else {
        return Err("expected open workflow".into());
    };
    assert!(matches!(
        panels.get(&PanelId::new("reviews")?),
        Some(PanelStatus::Satisfied { .. })
    ));
    assert!(matches!(steps.get(&StepId::new("verify")?), Some(StepStatus::Active)));

    let done = recovered
        .submit_result(SubmitStepResult::new(
            stream(),
            NonZeroU64::new(8).unwrap(),
            StepId::new("verify").unwrap(),
            AgentId::new("kit").unwrap(),
            ResultId::new("verify-1").unwrap(),
            EvidenceRef::new("ev-verify").unwrap(),
        ))
        .await?;
    assert_eq!(done.revision(), Some(9));
    assert_eq!(
        recovered
            .submit_result(SubmitStepResult::new(
                stream(),
                NonZeroU64::new(9).unwrap(),
                StepId::new("verify").unwrap(),
                AgentId::new("kit").unwrap(),
                ResultId::new("verify-1").unwrap(),
                EvidenceRef::new("ev-verify").unwrap(),
            ))
            .await?
            .revision(),
        Some(9)
    );
    assert_eq!(
        recovered
            .submit_result(SubmitStepResult::new(
                stream(),
                NonZeroU64::new(9).unwrap(),
                StepId::new("verify").unwrap(),
                AgentId::new("kit").unwrap(),
                ResultId::new("other").unwrap(),
                EvidenceRef::new("ev-other").unwrap(),
            ))
            .await,
        Err(WorkflowDispatchError::Decide(WorkflowError::DuplicateResult))
    );

    let cancelled = recovered
        .cancel(CancelJob::new(stream(), NonZeroU64::new(9).unwrap()))
        .await?;
    assert!(matches!(cancelled.phase(), WorkflowPhase::Cancelled { .. }));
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
                        id: StepId::new("only").unwrap(),
                        assignee: AgentId::new("remy").unwrap(),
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
