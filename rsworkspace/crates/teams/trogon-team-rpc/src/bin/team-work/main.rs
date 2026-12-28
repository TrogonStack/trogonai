#[path = "../common/report.rs"]
mod report;

use anyhow::{Result, ensure};
use clap::{Parser, Subcommand};
use serde_json::{Map, Value};
use std::num::NonZeroU64;
use std::time::Duration;
use trogon_peer_nats::{
    PeerAccount, PeerCaller, PeerConnectionId, PeerRequestTimeout, PeerRequesterConfig, PeerTenant,
};
use trogon_team_rpc::{JobRpcClient, WorkRpcClient, authenticated_worker};
use trogonai_proto::teams::{
    ClaimWorkRequest, CompleteWorkRequest, EligibleWork, GetJobRequest, GetWorkRequest, JobDependency,
    JobDependencyTarget, JobPanelDef, JobPanelView, JobPlan, JobReviewView, JobStepDef, JobStepView, JobView,
    ListEligibleWorkRequest, ListEligibleWorkResponse, ProjectId, RenewWorkRequest, SubmitReviewRequest,
    SubmitStepResultRequest, TeamId, WorkView,
};

mod constants;

/// Claim role work and contribute to Team jobs as an enrolled Agent without replacing its connector.
#[derive(Parser)]
struct Options {
    #[arg(long)]
    tenant: String,
    #[arg(long)]
    caller: String,
    #[arg(long)]
    connection: String,
    #[arg(long)]
    project: String,
    #[arg(long)]
    team: String,
    #[command(subcommand)]
    operation: Operation,
}

#[derive(Subcommand)]
enum Operation {
    /// Discover eligible role offers without claiming.
    List {
        /// Opt-in page size for keyset pagination (1..=128).
        #[arg(long, value_parser = clap::value_parser!(u32).range(1..=constants::MAX_PAGE_SIZE))]
        page_size: Option<u32>,
        /// Continue after this exclusive task ID. Requires `--page-size`.
        #[arg(long, requires = "page_size")]
        after_task_id: Option<String>,
    },
    /// Claim one eligible offer by role without a task ID. Does not execute work.
    ClaimNext {
        #[arg(long)]
        role: String,
        /// Only claim work whose full offered budget fits this limit.
        #[arg(long)]
        max_budget: NonZeroU64,
        /// Keep scanning until a claim, an error, or this many seconds elapse.
        #[arg(long, value_parser = clap::value_parser!(u64).range(1..=constants::MAX_WAIT_SECONDS))]
        wait_seconds: Option<u64>,
    },
    /// Read safe work status without claiming.
    Get {
        #[arg(long)]
        task: String,
    },
    Claim {
        #[arg(long)]
        task: String,
        #[arg(long)]
        revision: NonZeroU64,
        #[arg(long)]
        role: String,
        /// Requested claim budget. Must not exceed the offer budget.
        #[arg(long)]
        budget: Option<u64>,
    },
    Renew {
        #[arg(long)]
        task: String,
        #[arg(long)]
        revision: NonZeroU64,
        #[arg(long)]
        fencing_token: NonZeroU64,
    },
    Complete {
        #[arg(long)]
        task: String,
        #[arg(long)]
        revision: NonZeroU64,
        #[arg(long)]
        fencing_token: NonZeroU64,
        #[arg(long)]
        result_id: String,
        #[arg(long)]
        correlation_id: String,
        #[arg(long)]
        evidence_ref: String,
    },
    /// Read safe job status without submitting results.
    GetJob {
        #[arg(long)]
        job: String,
    },
    SubmitStepResult {
        #[arg(long)]
        job: String,
        #[arg(long)]
        revision: NonZeroU64,
        #[arg(long)]
        step_id: String,
        #[arg(long)]
        result_id: String,
        #[arg(long)]
        evidence_ref: String,
    },
    SubmitReview {
        #[arg(long)]
        job: String,
        #[arg(long)]
        revision: NonZeroU64,
        #[arg(long)]
        panel_id: String,
        #[arg(long)]
        review_id: String,
        #[arg(long)]
        evidence_ref: String,
    },
}

#[derive(Clone)]
struct Scope {
    project_id: String,
    team_id: String,
}

fn opaque(label: &str, value: impl Into<String>) -> Result<String> {
    let value = value.into();
    ensure!(
        !value.is_empty()
            && value.trim() == value.as_str()
            && value.len() <= constants::MAX_OPAQUE_BYTES
            && !value.chars().any(char::is_control),
        "invalid {label}"
    );
    Ok(value)
}

fn scope(tenant: &str, project: String, team: String) -> Result<Scope> {
    opaque("tenant", tenant)?;
    Ok(Scope {
        project_id: opaque("project", project)?,
        team_id: opaque("team", team)?,
    })
}

fn project_id(scope: &Scope) -> buffa::MessageField<ProjectId, buffa::Inline<ProjectId>> {
    ProjectId {
        value: scope.project_id.clone(),
    }
    .into()
}

fn team_id(scope: &Scope) -> buffa::MessageField<TeamId, buffa::Inline<TeamId>> {
    TeamId {
        value: Some(scope.team_id.clone()),
    }
    .into()
}

fn work_page(work: WorkView) -> Value {
    let mut page = Map::from_iter([
        ("task_id".into(), Value::from(work.task_id)),
        ("revision".into(), Value::from(work.revision)),
        ("status".into(), Value::from(work.status)),
        ("offer_id".into(), Value::from(work.offer_id)),
        ("role_id".into(), Value::from(work.role_id)),
        ("correlation_id".into(), Value::from(work.correlation_id)),
        ("evidence_ref".into(), Value::from(work.evidence_ref)),
        (
            "required_capabilities".into(),
            Value::Array(work.required_capabilities.into_iter().map(Value::String).collect()),
        ),
        ("offer_budget".into(), Value::from(work.offer_budget)),
        ("fencing_token".into(), Value::from(work.fencing_token)),
        ("holder_id".into(), Value::from(work.holder_id)),
        ("result_id".into(), Value::from(work.result_id)),
        ("result_correlation_id".into(), Value::from(work.result_correlation_id)),
        ("result_evidence_ref".into(), Value::from(work.result_evidence_ref)),
    ]);
    if let Some(expiry) = work.claim_expires_at_ms {
        page.insert("claim_expires_at_ms".into(), expiry.into());
    }
    if let Some(budget) = work.claim_budget {
        page.insert("claim_budget".into(), budget.into());
    }
    Value::Object(page)
}

fn offer_page(offer: EligibleWork) -> Value {
    let mut fields = Map::from_iter([
        ("task_id".into(), Value::from(offer.task_id)),
        ("revision".into(), Value::from(offer.revision)),
        ("role_id".into(), Value::from(offer.role_id)),
        ("offer_budget".into(), Value::from(offer.offer_budget)),
    ]);
    if offer.private_only == Some(true) {
        fields.insert("private_only".into(), Value::Bool(true));
    }
    Value::Object(fields)
}

fn offers_page(response: ListEligibleWorkResponse) -> Result<Value> {
    let next = response.next_after_task_id;
    let last_task_id = response.offers.last().and_then(|offer| offer.task_id.clone());
    let mut page = Map::from_iter([(
        "offers".into(),
        Value::Array(response.offers.into_iter().map(offer_page).collect()),
    )]);
    if let Some(cursor) = next {
        let cursor = opaque("next_after_task_id", cursor).map_err(|_| anyhow::anyhow!("malformed server cursor"))?;
        ensure!(
            last_task_id.as_deref() == Some(cursor.as_str()),
            "malformed server cursor"
        );
        page.insert("next_after_task_id".into(), cursor.into());
    }
    Ok(Value::Object(page))
}

fn dependency(dep: JobDependency) -> Value {
    match dep.target {
        Some(JobDependencyTarget::StepId(id)) => Value::Object(Map::from_iter([("step_id".into(), id.into())])),
        Some(JobDependencyTarget::PanelId(id)) => Value::Object(Map::from_iter([("panel_id".into(), id.into())])),
        None => Value::Null,
    }
}

fn step_def(step: JobStepDef) -> Value {
    Value::Object(Map::from_iter([
        ("step_id".into(), Value::from(step.step_id)),
        ("assignee_agent_id".into(), Value::from(step.assignee_agent_id)),
        (
            "depends_on".into(),
            Value::Array(step.depends_on.into_iter().map(dependency).collect()),
        ),
    ]))
}

fn panel_def(panel: JobPanelDef) -> Value {
    Value::Object(Map::from_iter([
        ("panel_id".into(), Value::from(panel.panel_id)),
        (
            "required_reviewer_ids".into(),
            Value::Array(panel.required_reviewer_ids.into_iter().map(Value::String).collect()),
        ),
        ("quorum".into(), Value::from(panel.quorum)),
        (
            "depends_on".into(),
            Value::Array(panel.depends_on.into_iter().map(dependency).collect()),
        ),
    ]))
}

fn plan_page(plan: JobPlan) -> Value {
    Value::Object(Map::from_iter([
        ("request_id".into(), Value::from(plan.request_id)),
        (
            "steps".into(),
            Value::Array(plan.steps.into_iter().map(step_def).collect()),
        ),
        (
            "panels".into(),
            Value::Array(plan.panels.into_iter().map(panel_def).collect()),
        ),
    ]))
}

fn step_page(step: JobStepView) -> Value {
    Value::Object(Map::from_iter([
        ("step_id".into(), Value::from(step.step_id)),
        ("assignee_agent_id".into(), Value::from(step.assignee_agent_id)),
        ("status".into(), Value::from(step.status)),
        ("result_id".into(), Value::from(step.result_id)),
        ("evidence_ref".into(), Value::from(step.evidence_ref)),
    ]))
}

fn review_page(review: JobReviewView) -> Value {
    Value::Object(Map::from_iter([
        ("reviewer_id".into(), Value::from(review.reviewer_id)),
        ("review_id".into(), Value::from(review.review_id)),
        ("evidence_ref".into(), Value::from(review.evidence_ref)),
    ]))
}

fn panel_page(panel: JobPanelView) -> Value {
    Value::Object(Map::from_iter([
        ("panel_id".into(), Value::from(panel.panel_id)),
        (
            "required_reviewer_ids".into(),
            Value::Array(panel.required_reviewer_ids.into_iter().map(Value::String).collect()),
        ),
        ("quorum".into(), Value::from(panel.quorum)),
        ("status".into(), Value::from(panel.status)),
        (
            "reviews".into(),
            Value::Array(panel.reviews.into_iter().map(review_page).collect()),
        ),
    ]))
}

fn job_page(job: JobView) -> Value {
    let plan = job.plan.into_option().map_or(Value::Null, plan_page);
    Value::Object(Map::from_iter([
        ("job_id".into(), Value::from(job.job_id)),
        ("revision".into(), Value::from(job.revision)),
        ("status".into(), Value::from(job.status)),
        ("plan".into(), plan),
        (
            "steps".into(),
            Value::Array(job.steps.into_iter().map(step_page).collect()),
        ),
        (
            "panels".into(),
            Value::Array(job.panels.into_iter().map(panel_page).collect()),
        ),
    ]))
}

fn require_work(work: buffa::MessageField<WorkView, buffa::Inline<WorkView>>) -> Result<WorkView> {
    work.into_option().ok_or_else(|| anyhow::anyhow!("missing work"))
}

fn require_job(job: buffa::MessageField<JobView, buffa::Inline<JobView>>) -> Result<JobView> {
    job.into_option().ok_or_else(|| anyhow::anyhow!("missing job"))
}

async fn execute(
    work_rpc: &WorkRpcClient,
    job_rpc: &JobRpcClient,
    scope: &Scope,
    operation: Operation,
) -> Result<Value> {
    match operation {
        Operation::List {
            page_size,
            after_task_id,
        } => {
            let after_task_id = after_task_id
                .map(|task_id| opaque("after_task_id", task_id))
                .transpose()?;
            let request = ListEligibleWorkRequest {
                project_id: project_id(scope),
                team_id: team_id(scope),
                page_size,
                after_task_id,
                worker_match: Default::default(),
            };
            let response = work_rpc.list_eligible_work(&request).await?;
            ensure!(
                page_size.is_none_or(|size| response.offers.len() <= size as usize)
                    && request.after_task_id.as_ref().is_none_or(|after| response
                        .offers
                        .iter()
                        .all(|offer| offer.task_id.as_ref().is_some_and(|id| id > after))),
                "server ignored work page bounds"
            );
            offers_page(response)
        }
        Operation::ClaimNext {
            role,
            max_budget,
            wait_seconds,
        } => {
            let role = opaque("role", role)?;
            let project = ProjectId {
                value: scope.project_id.clone(),
            };
            let team = TeamId {
                value: Some(scope.team_id.clone()),
            };
            let claim = trogon_team_rpc::wait_for_role(
                work_rpc,
                project,
                team,
                &role,
                max_budget.get(),
                Duration::from_secs(wait_seconds.unwrap_or_default()),
            )
            .await?;
            Ok(claim
                .map(work_page)
                .unwrap_or_else(|| Value::Object(Map::from_iter([("status".into(), "no_work".into())]))))
        }
        Operation::Get { task } => {
            let task_id = opaque("task", task)?;
            let response = work_rpc
                .get_work(&GetWorkRequest {
                    project_id: project_id(scope),
                    team_id: team_id(scope),
                    task_id: Some(task_id),
                })
                .await?;
            Ok(work_page(require_work(response.work)?))
        }
        Operation::Claim {
            task,
            revision,
            role,
            budget,
        } => {
            let response = work_rpc
                .claim_work(&ClaimWorkRequest {
                    project_id: project_id(scope),
                    team_id: team_id(scope),
                    task_id: Some(opaque("task", task)?),
                    expected_revision: Some(revision.get()),
                    role_id: Some(opaque("role", role)?),
                    budget,
                })
                .await?;
            Ok(work_page(require_work(response.work)?))
        }
        Operation::Renew {
            task,
            revision,
            fencing_token,
        } => {
            let response = work_rpc
                .renew_work(&RenewWorkRequest {
                    project_id: project_id(scope),
                    team_id: team_id(scope),
                    task_id: Some(opaque("task", task)?),
                    expected_revision: Some(revision.get()),
                    fencing_token: Some(fencing_token.get()),
                })
                .await?;
            Ok(work_page(require_work(response.work)?))
        }
        Operation::Complete {
            task,
            revision,
            fencing_token,
            result_id,
            correlation_id,
            evidence_ref,
        } => {
            let response = work_rpc
                .complete_work(&CompleteWorkRequest {
                    project_id: project_id(scope),
                    team_id: team_id(scope),
                    task_id: Some(opaque("task", task)?),
                    expected_revision: Some(revision.get()),
                    fencing_token: Some(fencing_token.get()),
                    result_id: Some(opaque("result_id", result_id)?),
                    correlation_id: Some(opaque("correlation_id", correlation_id)?),
                    evidence_ref: Some(opaque("evidence_ref", evidence_ref)?),
                })
                .await?;
            Ok(work_page(require_work(response.work)?))
        }
        Operation::GetJob { job } => {
            let response = job_rpc
                .get_job(&GetJobRequest {
                    project_id: project_id(scope),
                    team_id: team_id(scope),
                    job_id: Some(opaque("job", job)?),
                })
                .await?;
            Ok(job_page(require_job(response.job)?))
        }
        Operation::SubmitStepResult {
            job,
            revision,
            step_id,
            result_id,
            evidence_ref,
        } => {
            let response = job_rpc
                .submit_step_result(&SubmitStepResultRequest {
                    project_id: project_id(scope),
                    team_id: team_id(scope),
                    job_id: Some(opaque("job", job)?),
                    expected_revision: Some(revision.get()),
                    step_id: Some(opaque("step_id", step_id)?),
                    result_id: Some(opaque("result_id", result_id)?),
                    evidence_ref: Some(opaque("evidence_ref", evidence_ref)?),
                })
                .await?;
            Ok(job_page(require_job(response.job)?))
        }
        Operation::SubmitReview {
            job,
            revision,
            panel_id,
            review_id,
            evidence_ref,
        } => {
            let response = job_rpc
                .submit_review(&SubmitReviewRequest {
                    project_id: project_id(scope),
                    team_id: team_id(scope),
                    job_id: Some(opaque("job", job)?),
                    expected_revision: Some(revision.get()),
                    panel_id: Some(opaque("panel_id", panel_id)?),
                    review_id: Some(opaque("review_id", review_id)?),
                    evidence_ref: Some(opaque("evidence_ref", evidence_ref)?),
                })
                .await?;
            Ok(job_page(require_job(response.job)?))
        }
    }
}

#[tokio::main]
async fn main() -> Result<()> {
    let options = Options::parse();
    let scope = scope(&options.tenant, options.project, options.team)?;
    let config = PeerRequesterConfig::new(
        PeerAccount::TenantAccount {
            tenant: PeerTenant::new(options.tenant)?,
        },
        PeerCaller::new(options.caller)?,
        PeerConnectionId::new(options.connection)?,
        PeerRequestTimeout::new(PeerRequestTimeout::MAX)?,
    );
    let client = authenticated_worker(&config).await?;
    let work_rpc = WorkRpcClient::new(client.clone(), config.clone());
    let job_rpc = JobRpcClient::new(client.clone(), config);
    let result = execute(&work_rpc, &job_rpc, &scope, options.operation).await;
    report::report(
        result,
        client.drain().await.map_err(Into::into),
        std::io::stdout().lock(),
    )
}

#[cfg(test)]
mod tests;
