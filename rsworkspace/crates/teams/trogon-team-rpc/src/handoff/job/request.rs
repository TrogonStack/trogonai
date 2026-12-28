use super::super::opaque;
use std::num::NonZeroU64;

use buffa::Message;
use trogon_team::WorkflowStreamId;
use trogon_team_service::TeamServiceError as Error;
use trogonai_proto::teams as wire;

use super::{revision, stream};

pub(super) struct SubmitResult {
    pub(super) expected: NonZeroU64,
    pub(super) step_id: String,
    pub(super) result_id: String,
    pub(super) evidence_ref: String,
}

pub(super) struct SubmitReview {
    pub(super) expected: NonZeroU64,
    pub(super) panel_id: String,
    pub(super) review_id: String,
    pub(super) evidence_ref: String,
}

pub(super) enum Action {
    Open(wire::JobPlan),
    SubmitResult(SubmitResult),
    SubmitReview(SubmitReview),
    Cancel(NonZeroU64),
    Get,
}

pub(super) struct Request {
    pub(super) stream: WorkflowStreamId,
    pub(super) action: Action,
}

fn require_scope(
    project_id: Option<&wire::ProjectId>,
    team_id: Option<&wire::TeamId>,
    job_id: Option<&str>,
    project: &wire::ProjectId,
    team: &str,
    tenant: &str,
) -> Result<WorkflowStreamId, Error> {
    if project_id != Some(project) {
        return Err(Error::Denied);
    }
    let team_id = team_id.and_then(|id| id.value.as_deref()).ok_or(Error::InvalidInput)?;
    if team_id != team {
        return Err(Error::Denied);
    }
    let job_id = job_id.filter(|id| opaque(id)).ok_or(Error::InvalidInput)?;
    stream(tenant, &project.value, team, job_id)
}

impl Request {
    pub(super) fn decode(
        method: &str,
        body: &[u8],
        project: &wire::ProjectId,
        team: &str,
        tenant: &str,
    ) -> Result<Self, Error> {
        if body.len() > 64 * 1024 {
            return Err(Error::InvalidInput);
        }
        Ok(match method {
            "OpenJob" => {
                let r = wire::OpenJobRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(
                    r.project_id.as_option(),
                    r.team_id.as_option(),
                    r.job_id.as_deref(),
                    project,
                    team,
                    tenant,
                )?;
                let plan = r.plan.into_option().ok_or(Error::InvalidInput)?;
                Self {
                    stream,
                    action: Action::Open(plan),
                }
            }
            "SubmitStepResult" => {
                let r = wire::SubmitStepResultRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(
                    r.project_id.as_option(),
                    r.team_id.as_option(),
                    r.job_id.as_deref(),
                    project,
                    team,
                    tenant,
                )?;
                Self {
                    stream,
                    action: Action::SubmitResult(SubmitResult {
                        expected: revision(r.expected_revision)?,
                        step_id: r.step_id.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?,
                        result_id: r.result_id.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?,
                        evidence_ref: r.evidence_ref.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?,
                    }),
                }
            }
            "SubmitReview" => {
                let r = wire::SubmitReviewRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(
                    r.project_id.as_option(),
                    r.team_id.as_option(),
                    r.job_id.as_deref(),
                    project,
                    team,
                    tenant,
                )?;
                Self {
                    stream,
                    action: Action::SubmitReview(SubmitReview {
                        expected: revision(r.expected_revision)?,
                        panel_id: r.panel_id.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?,
                        review_id: r.review_id.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?,
                        evidence_ref: r.evidence_ref.filter(|s| opaque(s)).ok_or(Error::InvalidInput)?,
                    }),
                }
            }
            "CancelJob" => {
                let r = wire::CancelJobRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(
                    r.project_id.as_option(),
                    r.team_id.as_option(),
                    r.job_id.as_deref(),
                    project,
                    team,
                    tenant,
                )?;
                Self {
                    stream,
                    action: Action::Cancel(revision(r.expected_revision)?),
                }
            }
            "GetJob" => {
                let r = wire::GetJobRequest::decode_from_slice(body).map_err(|_| Error::InvalidInput)?;
                let stream = require_scope(
                    r.project_id.as_option(),
                    r.team_id.as_option(),
                    r.job_id.as_deref(),
                    project,
                    team,
                    tenant,
                )?;
                Self {
                    stream,
                    action: Action::Get,
                }
            }
            _ => return Err(Error::NotFound),
        })
    }
}
