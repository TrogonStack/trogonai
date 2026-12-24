use super::*;
use api::IssueInboxScope as Wire;
use api::multi_select_swimlane::Field;
use board_runtime::views::{Inbox, SavedView, ViewError, ViewSpec};

fn requested_inbox(value: api::IssueInboxScope) -> Option<Inbox> {
    match value {
        Wire::Unspecified => None,
        Wire::All => Some(Inbox::All),
        Wire::Assigned => Some(Inbox::Assigned),
        Wire::Created => Some(Inbox::Created),
        Wire::Mentioned => Some(Inbox::Mentioned),
        Wire::Subscribed => Some(Inbox::Subscribed),
    }
}

fn view_scope<'a>(board: &str, scope: &'a str) -> &'a str {
    if board.is_empty() && scope.is_empty() {
        "personal"
    } else {
        scope
    }
}

fn view_error(error: anyhow::Error) -> ConnectError {
    match error.downcast_ref::<ViewError>() {
        Some(ViewError::Conflict) => ConnectError::new(ErrorCode::Aborted, error.to_string()),
        Some(ViewError::Missing) => missing("view not found"),
        None => service_error(error),
    }
}

fn output(v: SavedView) -> RpcResult<api::IssueView> {
    let filter = v
        .spec
        .filter
        .map(serde_json::from_value)
        .transpose()
        .map_err(|_| ConnectError::new(ErrorCode::Internal, "stored issue filter is invalid"))?;
    Ok(api::IssueView {
        presentation: v
            .spec
            .presentation
            .map(serde_json::from_value)
            .transpose()
            .map_err(|_| ConnectError::new(ErrorCode::Internal, "stored repository presentation is invalid"))?
            .into(),
        pinned: v.pinned,
        description: v.spec.description,
        icon: v.spec.icon,
        view_id: v.id,
        scope: v.scope,
        name: v.spec.name,
        query: v.spec.query,
        layout: v.spec.layout,
        revision: v.revision,
        filter: filter.into(),
        inbox: match v.spec.inbox {
            None => api::IssueInboxScope::Unspecified,
            Some(Inbox::All) => api::IssueInboxScope::All,
            Some(Inbox::Assigned) => api::IssueInboxScope::Assigned,
            Some(Inbox::Created) => api::IssueInboxScope::Created,
            Some(Inbox::Mentioned) => api::IssueInboxScope::Mentioned,
            Some(Inbox::Subscribed) => api::IssueInboxScope::Subscribed,
        }
        .into(),
        ..Default::default()
    })
}

impl Gateway {
    pub(super) async fn handle_list_issue_views(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueViewsRequest>,
    ) -> ServiceResult<api::IssueViews> {
        let req = input.to_owned_message();
        let caller = self.caller(&ctx, &req.board_id).await?;
        let views = self
            .store
            .list_views(&req.board_id, &caller)
            .await
            .map_err(view_error)?;
        Response::ok(api::IssueViews {
            views: views.into_iter().map(output).collect::<RpcResult<_>>()?,
            ..Default::default()
        })
    }

    pub(super) async fn handle_save_issue_view(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SaveIssueViewRequest>,
    ) -> ServiceResult<api::IssueView> {
        let req = input.to_owned_message();
        let caller = self.caller(&ctx, &req.board_id).await?;
        if let Some(filter) = req.filter.as_option() {
            issues::tenant_filter(filter)?;
        }
        let filter = req
            .filter
            .into_option()
            .map(serde_json::to_value)
            .transpose()
            .map_err(invalid)?;
        let presentation = req
            .presentation
            .into_option()
            .map(|options| {
                if let Some(group) = options.multi_select_swimlane.as_option() {
                    let valid_id = match &group.field {
                        Some(Field::TenantFieldId(id)) => board_domain::tenant_definitions::valid_definition_id(id),
                        Some(Field::BoardFieldId(id)) => {
                            !id.is_empty()
                                && id.len() <= 128
                                && id
                                    .bytes()
                                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
                        }
                        None => return Err(invalid("missing multi-select swimlane field")),
                    };
                    if options.swimlane.as_known() != Some(api::RepositorySwimlane::Unspecified) || !valid_id {
                        return Err(invalid("invalid multi-select swimlane field"));
                    }
                }
                let mut seen = std::collections::BTreeSet::new();
                let mut seen_steps = std::collections::BTreeSet::new();
                if options.swimlane.as_known().is_none()
                    || options.hidden_columns.iter().any(|column| {
                        matches!(column.as_known(), None | Some(api::IssueStatus::Unspecified))
                            || !seen.insert(column.to_i32())
                    })
                    || options.hidden_workflow_step_ids.iter().any(|id| {
                        board_domain::workflow_step::WorkflowStepId::parse(id.clone()).is_err()
                            || !seen_steps.insert(id.clone())
                    })
                    || (seen.len() == 7 && seen_steps.is_empty())
                {
                    return Err(invalid("invalid swimlane or hidden status columns"));
                }
                serde_json::to_value(options).map_err(invalid)
            })
            .transpose()?;
        let spec = ViewSpec {
            description: req.description,
            icon: req.icon,
            presentation,
            inbox: requested_inbox(req.inbox.as_known().ok_or_else(|| invalid("unknown inbox scope"))?),
            name: req.name,
            query: req.query,
            layout: req.layout,
            filter,
        };
        let view = self
            .store
            .change_view(
                &req.board_id,
                &caller,
                view_scope(&req.board_id, &req.scope),
                &req.view_id,
                req.if_revision,
                Some(spec),
            )
            .await
            .map_err(view_error)?
            .ok_or_else(|| ConnectError::new(ErrorCode::Internal, "saved view is missing"))?;
        Response::ok(output(view)?)
    }

    pub(super) async fn handle_duplicate_dashboard_view(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DuplicateDashboardViewRequest>,
    ) -> ServiceResult<api::IssueView> {
        let req = input.to_owned_message();
        let caller = self.caller(&ctx, "").await?;
        let view = self
            .store
            .duplicate_dashboard_view(
                &caller,
                &req.source_view_id,
                req.if_revision,
                &req.new_view_id,
                req.name,
            )
            .await
            .map_err(view_error)?;
        Response::ok(output(view)?)
    }

    pub(super) async fn handle_set_issue_view_pin(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SetIssueViewPinRequest>,
    ) -> ServiceResult<api::IssueView> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let view = self
            .store
            .set_view_pin(&p.board_id, &who, &p.scope, &p.view_id, p.if_revision, p.pinned)
            .await
            .map_err(view_error)?;
        Response::ok(output(view)?)
    }
    pub(super) async fn handle_delete_issue_view(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeleteIssueViewRequest>,
    ) -> ServiceResult<api::DeletedIssueView> {
        let req = input.to_owned_message();
        let caller = self.caller(&ctx, &req.board_id).await?;
        self.store
            .change_view(
                &req.board_id,
                &caller,
                view_scope(&req.board_id, &req.scope),
                &req.view_id,
                req.if_revision,
                None,
            )
            .await
            .map_err(view_error)?;
        Response::ok(api::DeletedIssueView::default())
    }
}
