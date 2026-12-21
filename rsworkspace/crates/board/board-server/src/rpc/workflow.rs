use super::{Gateway, RpcResult, api, invalid, service_error};
use board_domain::workflow::{
    GITHUB_AUTOMATION_REFERENCE_KIND, Workflow, WorkflowIntent, is_github_automation_reference_id,
};
use board_domain::workflow_step::{WorkflowBaseStatus, WorkflowStepId};
use board_runtime::access::Caller;
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};

fn ensure_client_reference(reference_id: &str, kind: &str) -> RpcResult<()> {
    if is_github_automation_reference_id(reference_id) || kind == GITHUB_AUTOMATION_REFERENCE_KIND {
        return Err(invalid("GitHub automation owns its workflow references"));
    }
    Ok(())
}

pub(super) fn base_status_out(base: WorkflowBaseStatus) -> api::IssueStatus {
    match base {
        WorkflowBaseStatus::Backlog => api::IssueStatus::Backlog,
        WorkflowBaseStatus::Todo => api::IssueStatus::Todo,
        WorkflowBaseStatus::InProgress => api::IssueStatus::InProgress,
        WorkflowBaseStatus::InReview => api::IssueStatus::InReview,
        WorkflowBaseStatus::Done => api::IssueStatus::Done,
        WorkflowBaseStatus::NotPlanned => api::IssueStatus::NotPlanned,
        WorkflowBaseStatus::Duplicate => api::IssueStatus::Duplicate,
    }
}

fn base_status_in(value: buffa::EnumValue<api::IssueStatus>) -> RpcResult<WorkflowBaseStatus> {
    match value.as_known() {
        Some(api::IssueStatus::Backlog) => Ok(WorkflowBaseStatus::Backlog),
        Some(api::IssueStatus::Todo) => Ok(WorkflowBaseStatus::Todo),
        Some(api::IssueStatus::InProgress) => Ok(WorkflowBaseStatus::InProgress),
        Some(api::IssueStatus::InReview) => Ok(WorkflowBaseStatus::InReview),
        Some(api::IssueStatus::Done) => Ok(WorkflowBaseStatus::Done),
        Some(api::IssueStatus::NotPlanned) => Ok(WorkflowBaseStatus::NotPlanned),
        Some(api::IssueStatus::Duplicate) => Ok(WorkflowBaseStatus::Duplicate),
        Some(api::IssueStatus::Unspecified) | None => Err(invalid("workflow base status is required")),
    }
}

pub(super) fn step_out(
    workflow: &Workflow,
    step: &board_domain::workflow::WorkflowStep,
    issue_count: u64,
) -> api::BoardWorkflowStep {
    api::BoardWorkflowStep {
        id: step.id.to_string(),
        name: step.name.clone(),
        base_status: base_status_out(step.base_status).into(),
        position: step.position,
        retired: step.retired,
        replacement_step_id: step.replacement_id.as_ref().map(ToString::to_string),
        issue_count,
        rule_count: workflow.reference_count(&step.id),
        default_for_base: workflow.is_default(&step.id),
        ..Default::default()
    }
}

async fn workflow_out(store: &board_runtime::Store, board: &str, caller: &Caller) -> RpcResult<api::BoardWorkflow> {
    let (workflow, usage) = store
        .board_workflow_with_usage(board, caller)
        .await
        .map_err(service_error)?;
    let can_edit = store
        .can_edit_board_workflow(board, caller)
        .await
        .map_err(service_error)?;
    let mut steps = workflow.steps.iter().collect::<Vec<_>>();
    steps.sort_by_key(|step| (step.retired, step.position, step.id.as_str()));
    Ok(api::BoardWorkflow {
        revision: workflow.revision,
        steps: steps
            .into_iter()
            .map(|step| {
                step_out(
                    &workflow,
                    step,
                    usage.get(step.id.as_str()).copied().unwrap_or_default(),
                )
            })
            .collect(),
        defaults: workflow
            .defaults
            .iter()
            .filter_map(|(base, step_id)| {
                Some(api::BoardWorkflowDefault {
                    base_status: base_status_out(WorkflowBaseStatus::from_id(*base)?).into(),
                    step_id: step_id.to_string(),
                    ..Default::default()
                })
            })
            .collect(),
        can_edit,
        ..Default::default()
    })
}

impl Gateway {
    pub(super) async fn handle_get_board_workflow(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetBoardWorkflowRequest>,
    ) -> ServiceResult<api::BoardWorkflow> {
        let request = input.to_owned_message();
        let caller = self.caller(&ctx, &request.board_id).await?;
        Response::ok(workflow_out(&self.store, &request.board_id, &caller).await?)
    }

    pub(super) async fn handle_create_board_workflow_step(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CreateBoardWorkflowStepRequest>,
    ) -> ServiceResult<api::BoardWorkflow> {
        let request = input.to_owned_message();
        let caller = self.caller(&ctx, &request.board_id).await?;
        let base_status = base_status_in(request.base_status)?;
        let step_id = if request.step_id.trim().is_empty() {
            WorkflowStepId::parse(format!("wfs_{}", ulid::Ulid::generate().to_string().to_lowercase()))
                .map_err(invalid)?
        } else {
            WorkflowStepId::parse(request.step_id).map_err(invalid)?
        };
        self.store
            .change_workflow(
                &request.board_id,
                &caller,
                request.if_revision,
                WorkflowIntent::CreateStep {
                    step_id,
                    name: request.name,
                    base_status,
                    position: request.position,
                    make_default: request.make_default,
                },
            )
            .await
            .map_err(service_error)?;
        Response::ok(workflow_out(&self.store, &request.board_id, &caller).await?)
    }

    pub(super) async fn handle_update_board_workflow_step(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::UpdateBoardWorkflowStepRequest>,
    ) -> ServiceResult<api::BoardWorkflow> {
        let request = input.to_owned_message();
        let caller = self.caller(&ctx, &request.board_id).await?;
        self.store
            .change_workflow(
                &request.board_id,
                &caller,
                request.if_revision,
                WorkflowIntent::UpdateStep {
                    step_id: WorkflowStepId::parse(request.step_id).map_err(invalid)?,
                    name: request.name,
                    position: request.position,
                    make_default: request.make_default,
                },
            )
            .await
            .map_err(service_error)?;
        Response::ok(workflow_out(&self.store, &request.board_id, &caller).await?)
    }

    pub(super) async fn handle_retire_board_workflow_step(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::RetireBoardWorkflowStepRequest>,
    ) -> ServiceResult<api::BoardWorkflow> {
        let request = input.to_owned_message();
        let caller = self.caller(&ctx, &request.board_id).await?;
        self.store
            .change_workflow(
                &request.board_id,
                &caller,
                request.if_revision,
                WorkflowIntent::RetireStep {
                    step_id: WorkflowStepId::parse(request.step_id).map_err(invalid)?,
                    replacement_id: request
                        .replacement_step_id
                        .map(WorkflowStepId::parse)
                        .transpose()
                        .map_err(invalid)?,
                    confirmed_issue_count: request.confirmed_issue_count,
                    confirmed_rule_count: request.confirmed_rule_count,
                },
            )
            .await
            .map_err(service_error)?;
        Response::ok(workflow_out(&self.store, &request.board_id, &caller).await?)
    }

    pub(super) async fn handle_set_board_workflow_reference(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SetBoardWorkflowReferenceRequest>,
    ) -> ServiceResult<api::BoardWorkflow> {
        let request = input.to_owned_message();
        let caller = self.caller(&ctx, &request.board_id).await?;
        ensure_client_reference(&request.reference_id, &request.kind)?;
        self.store
            .set_workflow_reference(
                &request.board_id,
                &caller,
                request.if_revision,
                request.reference_id,
                request.kind,
                WorkflowStepId::parse(request.step_id).map_err(invalid)?,
            )
            .await
            .map_err(service_error)?;
        Response::ok(workflow_out(&self.store, &request.board_id, &caller).await?)
    }

    pub(super) async fn handle_clear_board_workflow_reference(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ClearBoardWorkflowReferenceRequest>,
    ) -> ServiceResult<api::BoardWorkflow> {
        let request = input.to_owned_message();
        let caller = self.caller(&ctx, &request.board_id).await?;
        ensure_client_reference(&request.reference_id, "")?;
        self.store
            .clear_workflow_reference(&request.board_id, &caller, request.if_revision, request.reference_id)
            .await
            .map_err(service_error)?;
        Response::ok(workflow_out(&self.store, &request.board_id, &caller).await?)
    }
}
