use std::num::NonZeroU64;

use rmcp::model::{CallToolRequestParams, CallToolResult, ContentBlock};
use serde::de::DeserializeOwned;
use serde_json::Value;
use trogonai_proto::teams::{
    AdvanceReaderCursorRequest, ClaimWorkRequest, CompleteWorkRequest, GetJobRequest, GetWorkRequest, JobView,
    JoinChannelRequest, LeaveChannelRequest, ListChannelsRequest, ListEligibleWorkRequest, PostToChannelRequest,
    ProjectId, ReadChannelRequest, RenewWorkRequest, SubmitReviewRequest, SubmitStepResultRequest, TeamId, WorkView,
};

use crate::argument_issue::ArgumentIssue;
use crate::model_tool_spec::ModelToolSpec;
use crate::team_backend::{TeamChannelBackend, TeamJobBackend, TeamWorkBackend};
use crate::team_channel_text::ChannelPostText;
use crate::team_inputs::{
    ChannelListInput, ChannelMarkReadInput, ChannelPostInput, ChannelReadInput, ChannelRevisionInput, JobGetInput,
    JobSubmitReviewInput, JobSubmitStepResultInput, WorkClaimInput, WorkCompleteInput, WorkGetInput, WorkListInput,
    WorkRenewInput,
};
use crate::team_opaque::OpaqueId;
use crate::team_outputs::{
    channel_page, channel_summaries, job_page, offers_page, post_page, revision_page, work_page,
};
use crate::team_scope::TeamProjectScope;
use crate::team_tool_spec::constants::{
    CHANNEL_JOIN, CHANNEL_LEAVE, CHANNEL_LIST, CHANNEL_MARK_READ, CHANNEL_POST, CHANNEL_READ, JOB_GET,
    JOB_SUBMIT_REVIEW, JOB_SUBMIT_STEP_RESULT, WORK_CLAIM, WORK_COMPLETE, WORK_GET, WORK_LIST, WORK_RENEW,
};
use crate::{PeerMcpError, ToolArgumentError};

pub(crate) async fn channel_list<B: TeamChannelBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: ChannelListInput = parse_input(request, &CHANNEL_LIST)?;
    let page_size = match input.page_size {
        None => None,
        Some(size) if (1..=128).contains(&size) => Some(size),
        Some(_) => {
            return Err(invalid_value(
                &CHANNEL_LIST,
                "page_size",
                "is a channel page size from 1 through 128",
            ));
        }
    };
    let after_channel_id = match (&page_size, input.after_channel_id) {
        (None, Some(_)) => {
            return Err(invalid_value(
                &CHANNEL_LIST,
                "after_channel_id",
                "requires page_size from 1 through 128",
            ));
        }
        (_, None) => None,
        (Some(_), Some(value)) => Some(opaque(&CHANNEL_LIST, "after_channel_id", value)?.into_string()),
    };
    let query = ListChannelsRequest {
        project_id: project_id(scope),
        team_id: team_id(scope),
        page_size,
        after_channel_id,
    };
    let response = backend
        .list_channels(&query)
        .await
        .map_err(|error| PeerMcpError::TeamChannel(Box::new(error)))?;
    if (response.next_after_channel_id.is_some() && page_size.is_none())
        || page_size.is_some_and(|size| response.channels.len() > size as usize)
        || query.after_channel_id.as_ref().is_some_and(|after| {
            response
                .channels
                .iter()
                .any(|channel| channel.channel_id.as_ref().is_none_or(|id| id <= after))
        })
    {
        return Err(PeerMcpError::InvalidMetadata);
    }
    json_result(channel_summaries(response)?)
}

pub(crate) async fn channel_read<B: TeamChannelBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: ChannelReadInput = parse_input(request, &CHANNEL_READ)?;
    let channel = opaque(&CHANNEL_READ, "channel", input.channel)?;
    let limit = match input.limit {
        None => 32,
        Some(limit) if (1..=128).contains(&limit) => limit,
        Some(_) => {
            return Err(invalid_value(
                &CHANNEL_READ,
                "limit",
                "is an unread page size from 1 through 128",
            ));
        }
    };
    let after_revision = input
        .after_revision
        .map(|value| nonzero(&CHANNEL_READ, "after_revision", value).map(NonZeroU64::get))
        .transpose()?;
    let channel_id = channel.into_string();
    let response = backend
        .read_channel(&ReadChannelRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            channel_id: Some(channel_id.clone()),
            limit: Some(limit),
            after_revision,
        })
        .await
        .map_err(|error| PeerMcpError::TeamChannel(Box::new(error)))?;
    if !trogon_team_rpc::valid_channel_page(&response, limit, after_revision, &channel_id) {
        return Err(PeerMcpError::InvalidMetadata);
    }
    json_result(channel_page(response)?)
}

pub(crate) async fn channel_join<B: TeamChannelBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: ChannelRevisionInput = parse_input(request, &CHANNEL_JOIN)?;
    let revision = nonzero(&CHANNEL_JOIN, "revision", input.revision)?;
    let channel = opaque(&CHANNEL_JOIN, "channel", input.channel)?;
    let response = backend
        .join_channel(&JoinChannelRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            channel_id: Some(channel.into_string()),
            expected_revision: Some(revision.get()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamChannel(Box::new(error)))?;
    json_result(revision_page(response.revision))
}

pub(crate) async fn channel_leave<B: TeamChannelBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: ChannelRevisionInput = parse_input(request, &CHANNEL_LEAVE)?;
    let revision = nonzero(&CHANNEL_LEAVE, "revision", input.revision)?;
    let channel = opaque(&CHANNEL_LEAVE, "channel", input.channel)?;
    let response = backend
        .leave_channel(&LeaveChannelRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            channel_id: Some(channel.into_string()),
            expected_revision: Some(revision.get()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamChannel(Box::new(error)))?;
    json_result(revision_page(response.revision))
}

pub(crate) async fn channel_mark_read<B: TeamChannelBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: ChannelMarkReadInput = parse_input(request, &CHANNEL_MARK_READ)?;
    let revision = nonzero(&CHANNEL_MARK_READ, "revision", input.revision)?;
    let cursor = nonzero(&CHANNEL_MARK_READ, "cursor", input.cursor)?;
    let channel = opaque(&CHANNEL_MARK_READ, "channel", input.channel)?;
    let response = backend
        .advance_reader_cursor(&AdvanceReaderCursorRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            channel_id: Some(channel.into_string()),
            expected_revision: Some(revision.get()),
            cursor: Some(cursor.get()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamChannel(Box::new(error)))?;
    json_result(revision_page(response.revision))
}

pub(crate) async fn channel_post<B: TeamChannelBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: ChannelPostInput = parse_input(request, &CHANNEL_POST)?;
    let revision = nonzero(&CHANNEL_POST, "revision", input.revision)?;
    let channel = opaque(&CHANNEL_POST, "channel", input.channel)?;
    let request_id = opaque(&CHANNEL_POST, "request_id", input.request_id)?;
    let reply_to = input
        .reply_to
        .map(|value| opaque(&CHANNEL_POST, "reply_to", value))
        .transpose()?
        .map(OpaqueId::into_string);
    let mentions = input
        .mentions
        .unwrap_or_default()
        .into_iter()
        .map(|value| opaque(&CHANNEL_POST, "mentions", value).map(OpaqueId::into_string))
        .collect::<Result<Vec<_>, _>>()?;
    if mentions.iter().collect::<std::collections::HashSet<_>>().len() != mentions.len() {
        return Err(invalid_value(
            &CHANNEL_POST,
            "mentions",
            "must contain distinct identifiers",
        ));
    }
    let text = ChannelPostText::new(input.text).map_err(|_| {
        PeerMcpError::InvalidToolArguments(ToolArgumentError::new(
            &CHANNEL_POST,
            ArgumentIssue::InvalidValue {
                field: "text",
                rule: "is a non-empty UTF-8 post of at most 2048 bytes",
                source: trogon_peer::PeerValueError::InvalidContent,
            },
        ))
    })?;
    let response = backend
        .post_to_channel(&PostToChannelRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            channel_id: Some(channel.into_string()),
            expected_revision: Some(revision.get()),
            request_id: Some(request_id.into_string()),
            text: Some(text.into_string()),
            reply_to,
            mentions,
        })
        .await
        .map_err(|error| PeerMcpError::TeamChannel(Box::new(error)))?;
    json_result(post_page(response.revision, response.message_id))
}

pub(crate) async fn work_list<B: TeamWorkBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: WorkListInput = parse_input(request, &WORK_LIST)?;
    let page_size = match input.page_size {
        None => None,
        Some(size) if (1..=128).contains(&size) => Some(size),
        Some(_) => {
            return Err(invalid_value(
                &WORK_LIST,
                "page_size",
                "is an offer page size from 1 through 128",
            ));
        }
    };
    let after_task_id = match (&page_size, input.after_task_id) {
        (None, Some(_)) => {
            return Err(invalid_value(
                &WORK_LIST,
                "after_task_id",
                "requires page_size from 1 through 128",
            ));
        }
        (_, None) => None,
        (Some(_), Some(value)) => Some(opaque(&WORK_LIST, "after_task_id", value)?.into_string()),
    };
    let query = ListEligibleWorkRequest {
        project_id: project_id(scope),
        team_id: team_id(scope),
        page_size,
        after_task_id,
        worker_match: Default::default(),
    };
    let response = backend
        .list_eligible_work(&query)
        .await
        .map_err(|error| PeerMcpError::TeamWork(Box::new(error)))?;
    if page_size.is_some_and(|size| response.offers.len() > size as usize)
        || query.after_task_id.as_ref().is_some_and(|after| {
            response
                .offers
                .iter()
                .any(|offer| offer.task_id.as_ref().is_none_or(|id| id <= after))
        })
    {
        return Err(PeerMcpError::InvalidMetadata);
    }
    json_result(offers_page(response)?)
}

pub(crate) async fn work_get<B: TeamWorkBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: WorkGetInput = parse_input(request, &WORK_GET)?;
    let task = opaque(&WORK_GET, "task", input.task)?;
    let response = backend
        .get_work(&GetWorkRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            task_id: Some(task.into_string()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamWork(Box::new(error)))?;
    json_result(work_page(require_work(response.work)?))
}

pub(crate) async fn work_claim<B: TeamWorkBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: WorkClaimInput = parse_input(request, &WORK_CLAIM)?;
    let revision = nonzero(&WORK_CLAIM, "revision", input.revision)?;
    let task = opaque(&WORK_CLAIM, "task", input.task)?;
    let role = opaque(&WORK_CLAIM, "role", input.role)?;
    let response = backend
        .claim_work(&ClaimWorkRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            task_id: Some(task.into_string()),
            expected_revision: Some(revision.get()),
            role_id: Some(role.into_string()),
            budget: input.budget,
        })
        .await
        .map_err(|error| PeerMcpError::TeamWork(Box::new(error)))?;
    json_result(work_page(require_work(response.work)?))
}

pub(crate) async fn work_renew<B: TeamWorkBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: WorkRenewInput = parse_input(request, &WORK_RENEW)?;
    let revision = nonzero(&WORK_RENEW, "revision", input.revision)?;
    let fencing_token = nonzero(&WORK_RENEW, "fencing_token", input.fencing_token)?;
    let task = opaque(&WORK_RENEW, "task", input.task)?;
    let response = backend
        .renew_work(&RenewWorkRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            task_id: Some(task.into_string()),
            expected_revision: Some(revision.get()),
            fencing_token: Some(fencing_token.get()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamWork(Box::new(error)))?;
    json_result(work_page(require_work(response.work)?))
}

pub(crate) async fn work_complete<B: TeamWorkBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: WorkCompleteInput = parse_input(request, &WORK_COMPLETE)?;
    let revision = nonzero(&WORK_COMPLETE, "revision", input.revision)?;
    let fencing_token = nonzero(&WORK_COMPLETE, "fencing_token", input.fencing_token)?;
    let task = opaque(&WORK_COMPLETE, "task", input.task)?;
    let result_id = opaque(&WORK_COMPLETE, "result_id", input.result_id)?;
    let correlation_id = opaque(&WORK_COMPLETE, "correlation_id", input.correlation_id)?;
    let evidence_ref = opaque(&WORK_COMPLETE, "evidence_ref", input.evidence_ref)?;
    let response = backend
        .complete_work(&CompleteWorkRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            task_id: Some(task.into_string()),
            expected_revision: Some(revision.get()),
            fencing_token: Some(fencing_token.get()),
            result_id: Some(result_id.into_string()),
            correlation_id: Some(correlation_id.into_string()),
            evidence_ref: Some(evidence_ref.into_string()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamWork(Box::new(error)))?;
    json_result(work_page(require_work(response.work)?))
}

pub(crate) async fn job_get<B: TeamJobBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: JobGetInput = parse_input(request, &JOB_GET)?;
    let job = opaque(&JOB_GET, "job", input.job)?;
    let response = backend
        .get_job(&GetJobRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            job_id: Some(job.into_string()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamJob(Box::new(error)))?;
    json_result(job_page(require_job(response.job)?))
}

pub(crate) async fn job_submit_step_result<B: TeamJobBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: JobSubmitStepResultInput = parse_input(request, &JOB_SUBMIT_STEP_RESULT)?;
    let revision = nonzero(&JOB_SUBMIT_STEP_RESULT, "revision", input.revision)?;
    let job = opaque(&JOB_SUBMIT_STEP_RESULT, "job", input.job)?;
    let step_id = opaque(&JOB_SUBMIT_STEP_RESULT, "step_id", input.step_id)?;
    let result_id = opaque(&JOB_SUBMIT_STEP_RESULT, "result_id", input.result_id)?;
    let evidence_ref = opaque(&JOB_SUBMIT_STEP_RESULT, "evidence_ref", input.evidence_ref)?;
    let response = backend
        .submit_step_result(&SubmitStepResultRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            job_id: Some(job.into_string()),
            expected_revision: Some(revision.get()),
            step_id: Some(step_id.into_string()),
            result_id: Some(result_id.into_string()),
            evidence_ref: Some(evidence_ref.into_string()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamJob(Box::new(error)))?;
    json_result(job_page(require_job(response.job)?))
}

pub(crate) async fn job_submit_review<B: TeamJobBackend>(
    backend: &B,
    scope: &TeamProjectScope,
    request: CallToolRequestParams,
) -> Result<CallToolResult, PeerMcpError> {
    let input: JobSubmitReviewInput = parse_input(request, &JOB_SUBMIT_REVIEW)?;
    let revision = nonzero(&JOB_SUBMIT_REVIEW, "revision", input.revision)?;
    let job = opaque(&JOB_SUBMIT_REVIEW, "job", input.job)?;
    let panel_id = opaque(&JOB_SUBMIT_REVIEW, "panel_id", input.panel_id)?;
    let review_id = opaque(&JOB_SUBMIT_REVIEW, "review_id", input.review_id)?;
    let evidence_ref = opaque(&JOB_SUBMIT_REVIEW, "evidence_ref", input.evidence_ref)?;
    let response = backend
        .submit_review(&SubmitReviewRequest {
            project_id: project_id(scope),
            team_id: team_id(scope),
            job_id: Some(job.into_string()),
            expected_revision: Some(revision.get()),
            panel_id: Some(panel_id.into_string()),
            review_id: Some(review_id.into_string()),
            evidence_ref: Some(evidence_ref.into_string()),
        })
        .await
        .map_err(|error| PeerMcpError::TeamJob(Box::new(error)))?;
    json_result(job_page(require_job(response.job)?))
}

fn require_work(work: buffa::MessageField<WorkView, buffa::Inline<WorkView>>) -> Result<WorkView, PeerMcpError> {
    work.into_option().ok_or(PeerMcpError::InvalidMetadata)
}

fn require_job(job: buffa::MessageField<JobView, buffa::Inline<JobView>>) -> Result<JobView, PeerMcpError> {
    job.into_option().ok_or(PeerMcpError::InvalidMetadata)
}

fn project_id(scope: &TeamProjectScope) -> buffa::MessageField<ProjectId, buffa::Inline<ProjectId>> {
    ProjectId {
        value: scope.project_id().to_owned(),
    }
    .into()
}

fn team_id(scope: &TeamProjectScope) -> buffa::MessageField<TeamId, buffa::Inline<TeamId>> {
    TeamId {
        value: Some(scope.team_id().to_owned()),
    }
    .into()
}

fn opaque(spec: &'static ModelToolSpec, field: &'static str, value: String) -> Result<OpaqueId, PeerMcpError> {
    OpaqueId::new(value).map_err(|_| {
        PeerMcpError::InvalidToolArguments(ToolArgumentError::new(
            spec,
            ArgumentIssue::InvalidValue {
                field,
                rule: "is a non-empty opaque identifier of at most 128 bytes without control characters",
                source: trogon_peer::PeerValueError::InvalidContent,
            },
        ))
    })
}

fn nonzero(spec: &'static ModelToolSpec, field: &'static str, value: u64) -> Result<NonZeroU64, PeerMcpError> {
    NonZeroU64::new(value).ok_or_else(|| {
        PeerMcpError::InvalidToolArguments(ToolArgumentError::new(
            spec,
            ArgumentIssue::InvalidValue {
                field,
                rule: "is a positive integer",
                source: trogon_peer::PeerValueError::InvalidContent,
            },
        ))
    })
}

fn invalid_value(spec: &'static ModelToolSpec, field: &'static str, rule: &'static str) -> PeerMcpError {
    PeerMcpError::InvalidToolArguments(ToolArgumentError::new(
        spec,
        ArgumentIssue::InvalidValue {
            field,
            rule,
            source: trogon_peer::PeerValueError::InvalidContent,
        },
    ))
}

fn parse_input<T: DeserializeOwned>(
    request: CallToolRequestParams,
    spec: &'static ModelToolSpec,
) -> Result<T, PeerMcpError> {
    let arguments = request.arguments.unwrap_or_default();
    spec.check(&arguments)
        .map_err(|issue| PeerMcpError::InvalidToolArguments(ToolArgumentError::new(spec, issue)))?;
    serde_json::from_value(Value::Object(arguments)).map_err(PeerMcpError::InvalidArguments)
}

fn json_result(value: Value) -> Result<CallToolResult, PeerMcpError> {
    let text = serde_json::to_string(&value).map_err(PeerMcpError::Encode)?;
    Ok(CallToolResult::success(vec![ContentBlock::text(text)]))
}
