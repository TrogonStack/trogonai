use super::*;
use serde::Deserialize;

use std::process::Output;

#[derive(Debug, Deserialize, PartialEq)]
struct JobPage {
    job_id: Option<String>,
    revision: Option<u64>,
    status: Option<String>,
    steps: Vec<StepPage>,
    panels: Vec<PanelPage>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct StepPage {
    step_id: Option<String>,
    assignee_agent_id: Option<String>,
    status: Option<String>,
    result_id: Option<String>,
    evidence_ref: Option<String>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct PanelPage {
    panel_id: Option<String>,
    required_reviewer_ids: Vec<String>,
    status: Option<String>,
    reviews: Vec<ReviewPage>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct ReviewPage {
    reviewer_id: Option<String>,
    review_id: Option<String>,
    evidence_ref: Option<String>,
}

fn page(output: &Output) -> Result<JobPage> {
    anyhow::ensure!(output.status.success(), "packaged team-work exited unsuccessfully");
    Ok(serde_json::from_slice(&output.stdout)?)
}

async fn invoke(
    broker: &Broker,
    name: &str,
    args: impl IntoIterator<Item = impl AsRef<std::ffi::OsStr>>,
) -> Result<Output> {
    let mut command = broker
        .work_process(name)?
        .ok_or_else(|| anyhow::anyhow!("missing packaged team-work"))?;
    command.args(args);
    run_command(command, None).await
}

fn step_args(revision: u64) -> Vec<String> {
    vec![
        "submit-step-result".into(),
        "--job".into(),
        "release".into(),
        "--revision".into(),
        revision.to_string(),
        "--step-id".into(),
        "test".into(),
        "--result-id".into(),
        "run-1".into(),
        "--evidence-ref".into(),
        "report-1".into(),
    ]
}

fn review_args(revision: u64, review_id: &str, evidence_ref: &str) -> Vec<String> {
    vec![
        "submit-review".into(),
        "--job".into(),
        "release".into(),
        "--revision".into(),
        revision.to_string(),
        "--panel-id".into(),
        "review".into(),
        "--review-id".into(),
        review_id.into(),
        "--evidence-ref".into(),
        evidence_ref.into(),
    ]
}

#[tokio::test]
async fn packaged_job_cli_binds_agent_identity_and_rejects_wrong_submitter_or_replay() -> Result<()> {
    let broker = Broker::start().await?;
    let Some(_) = broker.work_process("remy")? else {
        // Cargo unit tests do not receive the packaged binary. Bazel supplies it.
        return Ok(());
    };
    let service = broker.service().await?;
    let setup = Setup::new(jetstream::new(service.clone())).await?;
    let host = setup.work_host().await?;
    let peers = host.register(&service).await?;
    let jobs = host.register_jobs(&service).await?;
    setup.js.query_account().await?;
    let operator = Operator::new().await?;
    let app = operator.router(&setup, &host);
    operator.activity(&setup, &host).await?;
    let open = release_job();
    let body = send(&app, &operator, JOB, "OpenJob", &open, StatusCode::OK).await?;
    let opened = OpenJobResponse::decode_from_slice(&body)?;
    assert_eq!(opened.job.panels[0].status.as_deref(), Some("pending"));
    for name in ["remy", "quinn"] {
        broker.rpc(name).await?.enroll(&enrollment(name, "one")).await?;
    }

    let initial = page(&invoke(&broker, "remy", ["get-job", "--job", "release"]).await?)?;
    assert_eq!(initial.job_id.as_deref(), Some("release"));
    assert_eq!(initial.status.as_deref(), Some("open"));
    assert_eq!(initial.steps[0].assignee_agent_id.as_deref(), Some("remy"));
    assert_eq!(initial.panels[0].required_reviewer_ids, ["quinn", "remy"]);

    let revision = opened.job.revision.ok_or_else(|| anyhow::anyhow!("missing revision"))?;
    anyhow::ensure!(
        !invoke(&broker, "quinn", step_args(revision)).await?.status.success(),
        "non-assignee submitted step result"
    );

    let done = page(&invoke(&broker, "remy", step_args(revision)).await?)?;
    assert_eq!(done.steps[0].assignee_agent_id.as_deref(), Some("remy"));
    assert_eq!(done.steps[0].status.as_deref(), Some("completed"));
    assert_eq!(done.steps[0].result_id.as_deref(), Some("run-1"));
    assert_eq!(done.steps[0].evidence_ref.as_deref(), Some("report-1"));
    assert_eq!(done.panels[0].status.as_deref(), Some("active"));
    let revision = done.revision.ok_or_else(|| anyhow::anyhow!("missing revision"))?;

    let first = page(&invoke(&broker, "quinn", review_args(revision, "opinion-1", "report-2")).await?)?;
    assert_eq!(first.panels[0].status.as_deref(), Some("active"));
    assert_eq!(first.panels[0].reviews.len(), 1);
    assert_eq!(first.panels[0].reviews[0].reviewer_id.as_deref(), Some("quinn"));
    assert_eq!(first.panels[0].reviews[0].review_id.as_deref(), Some("opinion-1"));

    assert_eq!(
        page(&invoke(&broker, "quinn", review_args(revision, "opinion-1", "report-2")).await?)?,
        first
    );

    let revision = first.revision.ok_or_else(|| anyhow::anyhow!("missing revision"))?;
    let unfinished = page(&invoke(&broker, "remy", ["get-job", "--job", "release"]).await?)?;
    assert_eq!(unfinished.panels[0].status.as_deref(), Some("active"));
    assert_eq!(unfinished.panels[0].reviews.len(), 1);
    assert_eq!(unfinished.panels[0].reviews[0].reviewer_id.as_deref(), Some("quinn"));
    assert!(
        !unfinished.panels[0]
            .reviews
            .iter()
            .any(|review| review.reviewer_id.as_deref() == Some("remy"))
    );

    let get = GetJobRequest {
        project_id: setup::project().into(),
        team_id: setup::team().into(),
        job_id: open.job_id.clone(),
    };
    let body = send(&app, &operator, JOB, "GetJob", &get, StatusCode::OK).await?;
    let visible = GetJobResponse::decode_from_slice(&body)?;
    assert_eq!(visible.job.panels[0].status.as_deref(), Some("active"));
    assert_eq!(visible.job.panels[0].reviews.len(), 1);
    assert_eq!(visible.job.panels[0].reviews[0].reviewer_id.as_deref(), Some("quinn"));
    assert!(
        !visible.job.panels[0]
            .reviews
            .iter()
            .any(|review| review.reviewer_id.as_deref() == Some("remy"))
    );

    anyhow::ensure!(
        !invoke(&broker, "quinn", review_args(revision, "opinion-2", "report-3"))
            .await?
            .status
            .success(),
        "already-reviewed agent submitted a second review"
    );

    anyhow::ensure!(
        !invoke(&broker, "remy", review_args(revision, "opinion-1", "report-3"))
            .await?
            .status
            .success(),
        "reviewer replayed another agent's review id"
    );

    let second = page(&invoke(&broker, "remy", review_args(revision, "opinion-2", "report-3")).await?)?;
    assert_eq!(second.panels[0].status.as_deref(), Some("satisfied"));
    assert_eq!(second.panels[0].reviews.len(), 2);
    let reviewers: Vec<_> = second.panels[0]
        .reviews
        .iter()
        .map(|review| review.reviewer_id.as_deref())
        .collect();
    assert!(reviewers.contains(&Some("quinn")));
    assert!(reviewers.contains(&Some("remy")));
    assert!(second.panels[0].reviews.iter().any(|review| {
        review.reviewer_id.as_deref() == Some("remy")
            && review.review_id.as_deref() == Some("opinion-2")
            && review.evidence_ref.as_deref() == Some("report-3")
    }));

    let body = send(&app, &operator, JOB, "GetJob", &get, StatusCode::OK).await?;
    let final_job = GetJobResponse::decode_from_slice(&body)?;
    assert_eq!(final_job.job.panels[0].status.as_deref(), Some("satisfied"));
    assert_eq!(final_job.job.panels[0].reviews.len(), 2);
    assert_eq!(final_job.job.status.as_deref(), Some("completed"));
    assert_eq!(second.status.as_deref(), Some("completed"));
    assert_eq!(final_job.job.revision, second.revision);
    assert_eq!(final_job.job.steps[0].assignee_agent_id.as_deref(), Some("remy"));
    assert_eq!(final_job.job.steps[0].result_id.as_deref(), Some("run-1"));

    let finished = page(&invoke(&broker, "remy", ["get-job", "--job", "release"]).await?)?;
    assert_eq!(finished, second);
    assert_eq!(finished.panels[0].reviews.len(), 2);
    assert_eq!(finished.steps[0].assignee_agent_id.as_deref(), Some("remy"));

    jobs.stop().await.map_err(|_| anyhow::anyhow!("stop jobs"))?;
    peers.stop().await.map_err(|_| anyhow::anyhow!("stop peers"))?;
    Ok(())
}
