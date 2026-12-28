use buffa::Message;
use trogon_team::{PanelStatus, StepStatus, WorkflowPhase};
use trogon_team_nats::WorkflowView;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

use super::plan::encode_plan;

pub(super) fn encode_response(method: &str, view: &WorkflowView) -> Result<Vec<u8>, Error> {
    let job = encode_view(view)?;
    Ok(match method {
        "OpenJob" => wire::OpenJobResponse { job: job.into() }.encode_to_vec(),
        "SubmitStepResult" => wire::SubmitStepResultResponse { job: job.into() }.encode_to_vec(),
        "SubmitReview" => wire::SubmitReviewResponse { job: job.into() }.encode_to_vec(),
        "CancelJob" => wire::CancelJobResponse { job: job.into() }.encode_to_vec(),
        "GetJob" => wire::GetJobResponse { job: job.into() }.encode_to_vec(),
        _ => return Err(Error::NotFound),
    })
}

fn encode_view(view: &WorkflowView) -> Result<wire::JobView, Error> {
    let scope = view.snapshot.scope.as_ref().ok_or(Error::InvalidHistory)?;
    let (status, plan, steps, panels) = match &view.snapshot.phase {
        WorkflowPhase::Missing => return Err(Error::NotFound),
        WorkflowPhase::Open { plan, steps, panels } => {
            let status = if view.snapshot.is_completed() {
                "completed"
            } else {
                "open"
            };
            (status, plan, steps, panels)
        }
        WorkflowPhase::Cancelled { plan, steps, panels } => ("cancelled", plan, steps, panels),
    };

    let step_views = plan
        .steps
        .iter()
        .map(|step| {
            let status = steps.get(&step.id).ok_or(Error::InvalidHistory)?;
            let (status, result_id, evidence_ref) = match status {
                StepStatus::Pending => ("pending", None, None),
                StepStatus::Active => ("active", None, None),
                StepStatus::Completed {
                    result_id, evidence, ..
                } => (
                    "completed",
                    Some(result_id.as_str().to_owned()),
                    Some(evidence.as_str().to_owned()),
                ),
            };
            Ok(wire::JobStepView {
                step_id: Some(step.id.as_str().to_owned()),
                assignee_agent_id: Some(step.assignee.as_str().to_owned()),
                status: Some(status.to_owned()),
                result_id,
                evidence_ref,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;

    let panel_views = plan
        .panels
        .iter()
        .map(|panel| {
            let status = panels.get(&panel.id).ok_or(Error::InvalidHistory)?;
            let (status, reviews) = match status {
                PanelStatus::Pending => ("pending", Vec::new()),
                PanelStatus::Active { reviews } | PanelStatus::Satisfied { reviews } => {
                    let status = if matches!(status, PanelStatus::Satisfied { .. }) {
                        "satisfied"
                    } else {
                        "active"
                    };
                    let reviews = reviews
                        .iter()
                        .map(|(reviewer, recorded)| wire::JobReviewView {
                            reviewer_id: Some(reviewer.as_str().to_owned()),
                            review_id: Some(recorded.review_id.as_str().to_owned()),
                            evidence_ref: Some(recorded.evidence.as_str().to_owned()),
                        })
                        .collect();
                    (status, reviews)
                }
            };
            Ok(wire::JobPanelView {
                panel_id: Some(panel.id.as_str().to_owned()),
                required_reviewer_ids: panel
                    .required_reviewers
                    .iter()
                    .map(|id| id.as_str().to_owned())
                    .collect(),
                quorum: Some(panel.quorum.get()),
                status: Some(status.to_owned()),
                reviews,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;

    Ok(wire::JobView {
        job_id: Some(scope.job_id.as_str().to_owned()),
        revision: view.snapshot.revision,
        status: Some(status.to_owned()),
        plan: encode_plan(plan).into(),
        steps: step_views,
        panels: panel_views,
    })
}
