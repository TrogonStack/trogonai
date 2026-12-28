//! Translate authenticated TeamJobService bytes onto [`WorkflowApi`].
//!
//! The host supplies the verified tenant, project, team, optional Agent and
//! current membership. This module never trusts caller, authority or time from
//! the request payload.

mod encode;
mod error;
mod plan;
mod request;

#[cfg(test)]
mod tests;

use std::num::NonZeroU64;

use trogon_decider_runtime::{StreamAppend, StreamRead};
use trogon_team::{
    AgentId, CancelJob, JobId, JobScope, OpenJob, PanelId, ReviewId, StepId, SubmitReview, SubmitStepResult,
    WorkflowPhase, WorkflowStreamId,
    workflow::{EvidenceRef, ResultId},
};
use trogon_team_nats::{WorkflowApi, WorkflowView};
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams::ProjectId;

use encode::encode_response;
use error::rejected;
use plan::{map_plan, participants};
use request::{Action, Request};

pub(super) struct Context<'a> {
    pub project: &'a ProjectId,
    pub team: &'a str,
    pub tenant: &'a str,
    pub agent: Option<&'a str>,
    pub members: &'a [String],
}

/// Only a verified administrator can open or cancel jobs. An enrolled
/// Agent can read its own jobs and submit its assigned work.
pub(super) async fn dispatch<S>(
    api: &WorkflowApi<S>,
    context: Context<'_>,
    method: &str,
    body: &[u8],
) -> Result<Vec<u8>, Error>
where
    S: StreamRead<WorkflowStreamId> + StreamAppend<WorkflowStreamId>,
{
    let Context {
        project,
        team,
        tenant,
        agent,
        members,
    } = context;
    let request = Request::decode(method, body, project, team, tenant)?;
    match (&request.action, agent) {
        (Action::Open(_) | Action::Cancel(_), Some(_)) => return Err(Error::Denied),
        (Action::SubmitResult(_) | Action::SubmitReview(_), None) => return Err(Error::Denied),
        _ => {}
    }
    if let Some(agent) = agent
        && !members.iter().any(|member| member == agent)
    {
        return Err(Error::Denied);
    }

    let view = match request.action {
        Action::Open(plan) => {
            let domain = map_plan(plan)?;
            for participant in participants(&domain) {
                if !members.iter().any(|member| member == participant) {
                    return Err(Error::Denied);
                }
            }
            api.open(OpenJob::new(request.stream.clone(), domain))
                .await
                .map_err(rejected)?
        }
        Action::Get => {
            let view = api.get(&request.stream).await.map_err(rejected)?;
            authorize_get(agent, &view)?;
            view
        }
        Action::Cancel(expected) => api
            .cancel(CancelJob::new(request.stream.clone(), expected))
            .await
            .map_err(rejected)?,
        Action::SubmitResult(submit) => {
            let agent = agent.ok_or(Error::Denied)?;
            api.submit_result(SubmitStepResult::new(
                request.stream.clone(),
                submit.expected,
                StepId::new(submit.step_id).map_err(|_| Error::InvalidInput)?,
                AgentId::new(agent).map_err(|_| Error::Denied)?,
                ResultId::new(submit.result_id).map_err(|_| Error::InvalidInput)?,
                EvidenceRef::new(submit.evidence_ref).map_err(|_| Error::InvalidInput)?,
            ))
            .await
            .map_err(rejected)?
        }
        Action::SubmitReview(submit) => {
            let agent = agent.ok_or(Error::Denied)?;
            api.submit_review(SubmitReview::new(
                request.stream.clone(),
                submit.expected,
                PanelId::new(submit.panel_id).map_err(|_| Error::InvalidInput)?,
                AgentId::new(agent).map_err(|_| Error::Denied)?,
                ReviewId::new(submit.review_id).map_err(|_| Error::InvalidInput)?,
                EvidenceRef::new(submit.evidence_ref).map_err(|_| Error::InvalidInput)?,
            ))
            .await
            .map_err(rejected)?
        }
    };

    encode_response(method, &view)
}

fn authorize_get(agent: Option<&str>, view: &WorkflowView) -> Result<(), Error> {
    let Some(agent) = agent else {
        return Ok(());
    };
    let plan = match &view.snapshot.phase {
        WorkflowPhase::Open { plan, .. } | WorkflowPhase::Cancelled { plan, .. } => plan,
        WorkflowPhase::Missing => return Err(Error::NotFound),
    };
    let assigned = plan.steps.iter().any(|step| step.assignee.as_str() == agent);
    let reviewer = plan
        .panels
        .iter()
        .any(|panel| panel.required_reviewers.iter().any(|id| id.as_str() == agent));
    if assigned || reviewer {
        Ok(())
    } else {
        Err(Error::Denied)
    }
}

pub(super) fn stream(tenant: &str, project: &str, team: &str, job_id: &str) -> Result<WorkflowStreamId, Error> {
    let scope = JobScope::new(
        tenant,
        project,
        team,
        JobId::new(job_id).map_err(|_| Error::InvalidInput)?,
    )
    .map_err(|_| Error::InvalidInput)?;
    WorkflowStreamId::try_from(scope).map_err(|_| Error::InvalidInput)
}

pub(super) fn revision(value: Option<u64>) -> Result<NonZeroU64, Error> {
    value.and_then(NonZeroU64::new).ok_or(Error::InvalidInput)
}
