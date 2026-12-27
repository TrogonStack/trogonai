use api::IssueCloseReason as Reason;
use api::IssueStatus as Wire;
use api::issue_field::Value;
use api::issue_patch::TenantTypeChange;
use api::issue_patch::{MilestoneChange, TypeChange};
mod assignment;
mod cloning;
mod forms;
mod query;
mod suggestions;
mod triage;
mod work;
use super::{Gateway, RpcResult, api, invalid, service_error};
use board_domain::issue::{FieldValue, Issue, IssueChange, IssueStatus, NewIssue};
use board_domain::tenant_definitions::Assignments;
use board_domain::workflow_step::{WorkflowBaseStatus, WorkflowStepId};
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};
use std::collections::{BTreeMap, BTreeSet};

fn status_in(value: buffa::EnumValue<api::IssueStatus>) -> RpcResult<IssueStatus> {
    Ok(match value.as_known() {
        Some(Wire::Unspecified | Wire::Backlog) => IssueStatus::Backlog,
        Some(Wire::Todo) => IssueStatus::Todo,
        Some(Wire::InProgress) => IssueStatus::InProgress,
        Some(Wire::InReview) => IssueStatus::InReview,
        Some(Wire::Done) => IssueStatus::Done,
        Some(Wire::NotPlanned) => IssueStatus::NotPlanned,
        Some(Wire::Duplicate) => return Err(invalid("a duplicate needs a canonical issue")),
        None => return Err(invalid("unknown issue status")),
    })
}

pub(super) fn status_out(value: &IssueStatus) -> api::IssueStatus {
    match value {
        IssueStatus::Backlog => api::IssueStatus::Backlog,
        IssueStatus::Todo => api::IssueStatus::Todo,
        IssueStatus::InProgress => api::IssueStatus::InProgress,
        IssueStatus::InReview => api::IssueStatus::InReview,
        IssueStatus::Done => api::IssueStatus::Done,
        IssueStatus::NotPlanned => api::IssueStatus::NotPlanned,
        IssueStatus::Duplicate { .. } => api::IssueStatus::Duplicate,
    }
}

pub(super) fn tenant_filter(filter: &api::IssueFilter) -> RpcResult<Assignments> {
    let assignments = Assignments {
        issue_type: filter.tenant_type_id.clone(),
        fields: filter
            .tenant_fields
            .iter()
            .map(|(id, v)| Ok((id.clone(), field_in(v.clone())?)))
            .collect::<RpcResult<_>>()?,
        ..Default::default()
    };
    if !assignments.valid_ids() {
        return Err(invalid("invalid tenant definition or option ID in filter"));
    }
    Ok(assignments)
}

fn field_in(value: api::IssueField) -> RpcResult<FieldValue> {
    Ok(
        match value.value.ok_or_else(|| invalid("expected an issue field value"))? {
            Value::Text(s) => FieldValue::Text(s),
            Value::Number(v) if v.is_finite() => FieldValue::Number(v),
            Value::Number(_) => return Err(invalid("expected a finite numeric field")),
            Value::Date(v) => FieldValue::Date(v),
            Value::SingleSelect(v) => FieldValue::SingleSelect(v),
            Value::MultiSelect(v) => {
                if v.values.is_empty()
                    || v.values.len() > 100
                    || v.values.iter().any(|id| id.trim().is_empty() || id.len() > 256)
                {
                    return Err(invalid("expected one to 100 selection options"));
                }
                FieldValue::MultiSelect(v.values.into_iter().collect())
            }
        },
    )
}
fn field_out(value: FieldValue) -> api::IssueField {
    api::IssueField {
        value: Some(match value {
            FieldValue::Text(s) => Value::Text(s),
            FieldValue::Number(v) => Value::Number(v),
            FieldValue::Date(v) => Value::Date(v),
            FieldValue::SingleSelect(v) => Value::SingleSelect(v),
            FieldValue::MultiSelect(v) => Value::MultiSelect(Box::new(api::IssueNames {
                values: v.into_iter().collect(),
                ..Default::default()
            })),
        }),
        ..Default::default()
    }
}
fn issue_out(issue: Issue) -> api::Issue {
    let state = if issue.is_open() {
        api::IssueState::Open
    } else {
        api::IssueState::Closed
    };
    let reason = issue.state_reason().map(str::to_owned);

    let data = issue.data;
    let status = status_out(&data.status);
    let duplicate_of = match data.status {
        IssueStatus::Duplicate { canonical } if !canonical.is_empty() => Some(canonical),
        _ => None,
    };
    api::Issue {
        attachments: issue
            .attachments
            .into_iter()
            .map(|a| api::IssueAttachment {
                number: a.number,
                name: a.name,
                size: a.size,
                ..Default::default()
            })
            .collect(),
        id: issue.id,
        thread_id: issue.thread_id,
        number: issue.number,
        pinned: issue.pinned,
        revision: issue.revision,
        author: issue.author,
        created_at_ms: issue.created_at_ms,
        updated_at_ms: issue.updated_at_ms,
        channel: data.channel.into(),
        title: data.title,
        body: data.body,
        status: status.into(),
        state: state.into(),
        state_reason: reason,
        duplicate_of_issue_id: duplicate_of,
        labels: data.labels.into_iter().collect(),
        assignees: data.assignees.into_iter().collect(),
        milestone: data.milestone,
        issue_type: data.issue_type,
        tenant_type_id: data.tenant.issue_type,
        tenant_type_name: data.tenant.type_name,
        tenant_fields: data
            .tenant
            .fields
            .into_iter()
            .map(|(id, v)| (id, field_out(v)))
            .collect(),
        tenant_field_names: data.tenant.field_names.into_iter().collect(),
        tenant_option_names: data.tenant.option_names.into_iter().collect(),
        tenant_selected_options: data
            .tenant
            .selected_options
            .into_iter()
            .map(|(field, options)| (field, super::tenant_definitions::options_out(options)))
            .collect(),
        pinned_tenant_field_ids: data.tenant.pinned_fields.into_iter().collect(),
        fields: data.fields.into_iter().map(|(k, v)| (k, field_out(v))).collect(),
        workflow_step_id: issue.workflow_step_id.map(|id| id.to_string()),
        started_at_ms: issue.started_at_ms,
        ..Default::default()
    }
}
pub(super) fn key<'a>(ctx: &'a RequestContext, body: Option<&'a str>) -> RpcResult<Option<&'a str>> {
    let header = ctx
        .headers()
        .get("idempotency-key")
        .map(|v| v.to_str())
        .transpose()
        .map_err(|_| invalid("invalid idempotency metadata"))?;
    if matches!((body,header),(Some(a),Some(b)) if a!=b) {
        return Err(invalid("conflicting idempotency key"));
    }
    Ok(body.or(header))
}
fn changes(p: api::IssuePatch) -> RpcResult<Vec<IssueChange>> {
    let mut edits = Vec::new();
    if let Some(kind) = p.tenant_type_change {
        edits.push(IssueChange::TenantType(match kind {
            TenantTypeChange::TenantTypeId(id) => Some(id),
            TenantTypeChange::ClearTenantType(_) => None,
        }));
    }
    for (id, value) in p.tenant_fields {
        edits.push(IssueChange::TenantField {
            id,
            value: Some(field_in(value)?),
        });
    }
    for id in p.clear_tenant_fields {
        edits.push(IssueChange::TenantField { id, value: None });
    }
    if let Some(pinned) = p.pinned {
        edits.push(IssueChange::Pinned(pinned));
    }
    if let Some(s) = p.title {
        edits.push(IssueChange::Title(s));
    }
    if let Some(s) = p.body {
        edits.push(IssueChange::Body(s));
    }
    if let Some(status) = p.status {
        if status.as_known() == Some(api::IssueStatus::Unspecified) {
            return Err(invalid("expected issue status"));
        }
        edits.push(IssueChange::Status(status_in(status)?));
    }
    if let Some(step_id) = p.workflow_step_id {
        edits.push(IssueChange::WorkflowStep(
            WorkflowStepId::parse(step_id).map_err(invalid)?,
        ));
    }
    if let Some(labels) = p.labels.into_option() {
        edits.push(IssueChange::Labels(labels.values.into_iter().collect()));
    }
    if let Some(assignees) = p.assignees.into_option() {
        edits.push(IssueChange::Assignees(assignees.values.into_iter().collect()));
    }
    if let Some(m) = p.milestone_change {
        edits.push(IssueChange::Milestone(match m {
            MilestoneChange::Milestone(s) => Some(s),
            MilestoneChange::ClearMilestone(_) => None,
        }));
    }
    if let Some(t) = p.type_change {
        edits.push(IssueChange::IssueType(match t {
            TypeChange::IssueType(s) => Some(s),
            TypeChange::ClearIssueType(_) => None,
        }));
    }
    let removed: BTreeSet<_> = p.clear_fields.into_iter().collect();
    let fields: BTreeMap<_, _> = p.fields.into_iter().collect();
    for (name, value) in fields {
        if removed.contains(&name) {
            return Err(invalid("cannot both set and clear the same field"));
        }
        edits.push(IssueChange::Field {
            name,
            value: Some(field_in(value)?),
        });
    }
    edits.extend(removed.into_iter().map(|name| IssueChange::Field { name, value: None }));
    if edits.is_empty() {
        return Err(invalid("an issue patch needs at least one change"));
    }
    Ok(edits)
}

fn close_changes(status: IssueStatus, step_id: Option<String>) -> RpcResult<Vec<IssueChange>> {
    let mut edits = vec![IssueChange::Status(status)];
    if let Some(step_id) = step_id {
        edits.push(IssueChange::WorkflowStep(
            WorkflowStepId::parse(step_id).map_err(invalid)?,
        ));
    }
    Ok(edits)
}
fn create_data(p: api::CreateIssueRequest) -> RpcResult<NewIssue> {
    Ok(NewIssue {
        tenant: Assignments {
            issue_type: p.tenant_type_id,
            fields: p
                .tenant_fields
                .into_iter()
                .map(|(id, v)| Ok((id, field_in(v)?)))
                .collect::<RpcResult<_>>()?,
            ..Default::default()
        },
        channel: p.channel.parse().map_err(invalid)?,
        title: p.title,
        body: p.body,
        status: status_in(p.status)?,
        assignees: p.assignees.into_iter().collect(),
        labels: p.labels.into_iter().collect(),
        issue_type: p.issue_type,
        milestone: p.milestone,
        fields: p
            .fields
            .into_iter()
            .map(|(k, v)| Ok((k, field_in(v)?)))
            .collect::<RpcResult<_>>()?,
    })
}
fn location(v: board_runtime::issues::transfers::IssueLocation) -> api::IssueLocation {
    api::IssueLocation {
        board_id: v.board,
        issue_id: v.id,
        number: v.number,
        ..Default::default()
    }
}
impl Gateway {
    pub(super) async fn handle_create_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CreateIssueRequest>,
    ) -> ServiceResult<api::Issue> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let default_status = p.status.as_known() == Some(api::IssueStatus::Unspecified);
        let board = p.board_id.clone();
        let key_value = p.idempotency_key.clone();
        let requested_step = p.workflow_step_id.clone();
        let mut data = create_data(p)?;
        let token = key(&ctx, key_value.as_deref())?;
        let workloads =
            Box::pin(self.validate_issue_assignees(&board, &caller, &data.channel, &data.assignees)).await?;
        let issue = if let Some(step_id) = requested_step {
            let workflow = self
                .store
                .board_workflow(&board, &caller)
                .await
                .map_err(service_error)?;
            let step_id = WorkflowStepId::parse(step_id).map_err(invalid)?;
            let step = workflow.resolve_explicit(&step_id, None).map_err(invalid)?;
            if !default_status && WorkflowBaseStatus::from_issue_status(&data.status) != step.base_status {
                return Err(invalid("workflow step base status"));
            }
            if step.base_status == WorkflowBaseStatus::Duplicate {
                return Err(invalid("a duplicate needs a canonical issue"));
            }
            data.status = step.base_status.to_issue_status(None).map_err(invalid)?;
            Box::pin(self.store.create_issue_at_step(&board, &caller, data, step_id, token)).await
        } else if default_status && !data.assignees.is_empty() {
            Box::pin(
                self.store
                    .create_assigned_issue(&board, &caller, data, !workloads.is_empty(), token),
            )
            .await
        } else {
            Box::pin(self.store.create_issue(&board, &caller, data, token)).await
        }
        .map_err(service_error)?;
        Response::ok(issue_out(issue))
    }
    pub(super) async fn handle_get_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueRequest>,
    ) -> ServiceResult<api::Issue> {
        let p = input.to_owned_message();
        let coordinate = self.canonical_issue(&ctx, &p.board_id, &p.issue_id).await?;
        let destination = self.for_board(&coordinate.board).await?;
        let issue = Box::pin(destination.store.get_scoped_issue(
            &coordinate.board,
            &super::issue_relationships::RequestCallers(self, &ctx),
            &coordinate.id,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(issue_out(issue))
    }
    async fn change_issue(
        &self,
        ctx: &RequestContext,
        board: &str,
        id: &str,
        revision: Option<u64>,
        mut edits: Vec<IssueChange>,
        token: Option<&str>,
    ) -> ServiceResult<api::Issue> {
        let caller = self.caller(ctx, board).await?;
        if let Some(edit) = edits.iter_mut().find(|e| matches!(e, IssueChange::Assignees(_)))
            && let IssueChange::Assignees(ids) = edit
        {
            let current = Box::pin(self.store.get_issue(board, &caller, id))
                .await
                .map_err(service_error)?;
            let workloads = Box::pin(self.validate_issue_assignees(board, &caller, &current.data.channel, ids)).await?;
            *edit = IssueChange::VerifiedAssignees {
                ids: std::mem::take(ids),
                workloads,
            };
        }
        let issue = Box::pin(self.store.update_scoped_issue(
            board,
            &super::issue_relationships::RequestCallers(self, ctx),
            id,
            revision,
            edits,
            key(ctx, token)?,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(issue_out(issue))
    }
    pub(super) async fn handle_update_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::UpdateIssueRequest>,
    ) -> ServiceResult<api::Issue> {
        let p = input.to_owned_message();
        let patch = p
            .patch
            .into_option()
            .ok_or_else(|| invalid("issue patch is required"))?;
        self.change_issue(
            &ctx,
            &p.board_id,
            &p.issue_id,
            p.if_revision,
            changes(patch)?,
            p.idempotency_key.as_deref(),
        )
        .await
    }
    pub(crate) async fn canonical_issue(
        &self,
        ctx: &RequestContext,
        board: &str,
        id: &str,
    ) -> RpcResult<board_runtime::issues::transfers::IssueLocation> {
        self.caller(ctx, board).await?;
        Box::pin(
            self.store
                .resolve_issue_location(board, &super::issue_relationships::RequestCallers(self, ctx), id),
        )
        .await
        .map_err(service_error)
    }
    pub(super) async fn handle_transfer_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::TransferIssueRequest>,
    ) -> ServiceResult<api::IssueTransfer> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let token = key(&ctx, p.idempotency_key.as_deref())?
            .ok_or_else(|| invalid("a transfer idempotency key is required"))?;
        let destination = board_runtime::issues::transfers::TransferDestination::with_step(
            &p.destination_board_id,
            p.destination_step_id.as_deref(),
        );
        let receipt = Box::pin(self.store.transfer_issue_to_step(
            &p.board_id,
            &super::issue_relationships::RequestCallers(self, &ctx),
            &p.issue_id,
            destination,
            p.if_revision,
            token,
        ))
        .await
        .map_err(service_error)?;
        let quarantined_edges = self
            .store
            .readable_transfer_quarantines(&super::issue_relationships::RequestCallers(self, &ctx), &receipt)
            .await
            .map_err(service_error)?
            .into_iter()
            .map(|edge| api::QuarantinedIssueTransferEdge {
                edge_kind: edge.edge_kind,
                from_issue_id: edge.from_issue_id,
                to_issue_id: edge.to_issue_id,
                reason: buffa::Enumeration::proto_name(&edge.reason).into(),
                conflicting_path_issue_ids: edge.conflicting_path_issue_ids,
                ..Default::default()
            })
            .collect();
        Response::ok(api::IssueTransfer {
            quarantined_edges,
            source: Some(location(receipt.source)).into(),
            destination: Some(location(receipt.destination)).into(),
            revision: receipt.revision,
            ..Default::default()
        })
    }
    pub(super) async fn handle_resolve_issue_location(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ResolveIssueLocationRequest>,
    ) -> ServiceResult<api::IssueLocation> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let owner = Box::pin(self.store.resolve_issue_location(
            &p.board_id,
            &super::issue_relationships::RequestCallers(self, &ctx),
            &p.issue_id,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(location(owner))
    }
    pub(super) async fn handle_close_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::CloseIssueRequest>,
    ) -> ServiceResult<api::Issue> {
        let p = input.to_owned_message();
        let status = match (p.reason.as_known(), p.duplicate_of_issue_id) {
            (Some(Reason::Unspecified | Reason::Completed), None) => IssueStatus::Done,
            (Some(Reason::NotPlanned), None) => IssueStatus::NotPlanned,
            (Some(Reason::Duplicate), Some(canonical)) if !canonical.is_empty() => IssueStatus::Duplicate { canonical },
            _ => return Err(invalid("invalid close reason or canonical issue")),
        };
        self.change_issue(
            &ctx,
            &p.board_id,
            &p.issue_id,
            p.if_revision,
            close_changes(status, p.workflow_step_id)?,
            p.idempotency_key.as_deref(),
        )
        .await
    }
    pub(super) async fn handle_reopen_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReopenIssueRequest>,
    ) -> ServiceResult<api::Issue> {
        let p = input.to_owned_message();
        let status = status_in(p.status)?;
        if matches!(
            status,
            IssueStatus::Done | IssueStatus::NotPlanned | IssueStatus::Duplicate { .. }
        ) {
            return Err(invalid("reopening requires an open status"));
        }
        let mut changes = vec![IssueChange::Status(status)];
        if let Some(step_id) = p.workflow_step_id {
            changes.push(IssueChange::WorkflowStep(
                WorkflowStepId::parse(step_id).map_err(invalid)?,
            ));
        }
        self.change_issue(
            &ctx,
            &p.board_id,
            &p.issue_id,
            p.if_revision,
            changes,
            p.idempotency_key.as_deref(),
        )
        .await
    }
}
fn deletion_out(t: board_runtime::issues::deletion::DeletedIssue) -> api::IssueDeletion {
    api::IssueDeletion {
        issue_id: t.id,
        number: t.number,
        revision: t.revision,
        deleted_by: t.actor,
        deleted_at_ms: t.deleted_at_ms,
        ..Default::default()
    }
}

impl Gateway {
    pub(super) async fn handle_delete_issue(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeleteIssueRequest>,
    ) -> ServiceResult<api::IssueDeletion> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let tombstone = Box::pin(
            self.store
                .delete_issue(&p.board_id, &caller, &p.issue_id, p.if_revision),
        )
        .await
        .map_err(service_error)?;
        Response::ok(deletion_out(tombstone))
    }
    pub(super) async fn handle_get_issue_deletion(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueDeletionRequest>,
    ) -> ServiceResult<api::IssueDeletion> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let tombstone = Box::pin(self.store.deleted_issue(&p.board_id, &caller, &p.issue_id))
            .await
            .map_err(service_error)?;
        Response::ok(deletion_out(tombstone))
    }
}
