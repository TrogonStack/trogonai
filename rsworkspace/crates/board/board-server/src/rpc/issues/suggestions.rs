use super::{Gateway, RpcResult, api, field_in, field_out, invalid, key, service_error};
use crate::rpc::issue_relationships::RequestCallers;
use board_runtime::issues::suggestions::{Action, CloseReason, Command, Confidence, Proposal, State, Suggestion};
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};
use std::collections::BTreeSet;

fn action_in(action: api::SuggestionAction) -> RpcResult<Action> {
    use api::suggestion_action::Change;
    Ok(
        match action.change.ok_or_else(|| invalid("missing suggestion action"))? {
            Change::SetType(name) => Action::SetType(name),
            Change::AddLabel(label) => Action::AddLabel(label),
            Change::AddField(field) => Action::AddField {
                name: field.name,
                value: field_in(
                    field
                        .value
                        .into_option()
                        .ok_or_else(|| invalid("missing field value"))?,
                )?,
            },
            Change::AddAssignee(id) => Action::AddAssignee(id),
            Change::CloseAsDuplicate(id) => Action::CloseIssue(CloseReason::Duplicate(id)),
            Change::CloseIssue(reason) => Action::CloseIssue(match reason.as_str() {
                "completed" => CloseReason::Completed,
                "not_planned" => CloseReason::NotPlanned,
                _ => return Err(invalid("unknown close reason")),
            }),
        },
    )
}

fn action_out(action: Action) -> api::SuggestionAction {
    use api::suggestion_action::Change;
    api::SuggestionAction {
        change: Some(match action {
            Action::SetType(name) => Change::SetType(name),
            Action::AddLabel(label) => Change::AddLabel(label),
            Action::AddField { name, value } => Change::AddField(Box::new(api::SuggestedField {
                name,
                value: buffa::MessageField::some(field_out(value)),
                ..Default::default()
            })),
            Action::AddAssignee(id) => Change::AddAssignee(id),
            Action::CloseIssue(CloseReason::Duplicate(id)) => Change::CloseAsDuplicate(id),
            Action::CloseIssue(CloseReason::Completed) => Change::CloseIssue("completed".into()),
            Action::CloseIssue(CloseReason::NotPlanned) => Change::CloseIssue("not_planned".into()),
        }),
        ..Default::default()
    }
}

fn state_name(state: State) -> &'static str {
    match state {
        State::Pending => "pending",
        State::Approved => "approved",
        State::Applied => "applied",
        State::Dismissed => "dismissed",
        State::Invalidated => "invalidated",
        State::Replaced => "replaced",
    }
}
fn wire(item: Suggestion) -> api::IssueSuggestion {
    api::IssueSuggestion {
        id: item.id,
        issue_id: item.issue_id,
        action: buffa::MessageField::some(action_out(item.proposal.action)),
        rationale: item.proposal.rationale,
        confidence: item.proposal.confidence.map(|c| {
            match c {
                Confidence::High => "HIGH",
                Confidence::Medium => "MEDIUM",
                Confidence::Low => "LOW",
            }
            .to_owned()
        }),
        actor_id: item.actor_id,
        created_at_ms: item.created_at_ms,
        state: state_name(item.state).into(),
        resolved_by: item.resolved_by,
        resolved_at_ms: item.resolved_at_ms,
        issue_event_revision: item.issue_event_revision,
        ..Default::default()
    }
}

impl Gateway {
    async fn change_suggestion(
        &self,
        ctx: &RequestContext,
        board: &str,
        issue: &str,
        cmd: Command,
        token: Option<&str>,
    ) -> ServiceResult<api::IssueSuggestion> {
        self.caller(ctx, board).await?;
        let item = Box::pin(self.store.change_issue_suggestion(
            board,
            &RequestCallers(self, ctx),
            issue,
            cmd,
            key(ctx, token)?,
            |channel, id| async move {
                let caller = self.caller(ctx, board).await?;
                let ids = BTreeSet::from([id.clone()]);
                let workloads = self.validate_issue_assignees(board, &caller, &channel, &ids).await?;
                Ok(workloads.contains(&id))
            },
        ))
        .await
        .map_err(service_error)?;
        Response::ok(wire(item))
    }

    pub(in crate::rpc) async fn handle_propose_issue_suggestion(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ProposeIssueSuggestionRequest>,
    ) -> ServiceResult<api::IssueSuggestion> {
        let p = input.to_owned_message();
        let confidence = p
            .confidence
            .as_deref()
            .map(|s| match s {
                "HIGH" => Ok(Confidence::High),
                "MEDIUM" => Ok(Confidence::Medium),
                "LOW" => Ok(Confidence::Low),
                _ => Err(invalid("unknown suggestion confidence")),
            })
            .transpose()?;
        let proposal = Proposal {
            action: action_in(
                p.action
                    .into_option()
                    .ok_or_else(|| invalid("missing suggestion action"))?,
            )?,
            rationale: p.rationale,
            confidence,
        };
        self.change_suggestion(
            &ctx,
            &p.board_id,
            &p.issue_id,
            Command::Propose(proposal),
            p.idempotency_key.as_deref(),
        )
        .await
    }
    pub(in crate::rpc) async fn handle_list_issue_suggestions(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueSuggestionsRequest>,
    ) -> ServiceResult<api::IssueSuggestionPage> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let state = match p.state.as_deref().unwrap_or("pending") {
            "all" => None,
            s => Some(
                [
                    State::Pending,
                    State::Approved,
                    State::Applied,
                    State::Dismissed,
                    State::Invalidated,
                    State::Replaced,
                ]
                .into_iter()
                .find(|state| state_name(*state) == s)
                .ok_or_else(|| invalid("unknown suggestion state filter"))?,
            ),
        };
        let suggestions = Box::pin(self.store.list_issue_suggestions(
            &p.board_id,
            &RequestCallers(self, &ctx),
            &p.issue_id,
            state,
            p.action.as_deref(),
        ))
        .await
        .map_err(service_error)?
        .into_iter()
        .map(wire)
        .collect();
        Response::ok(api::IssueSuggestionPage {
            suggestions,
            ..Default::default()
        })
    }
    pub(in crate::rpc) async fn handle_approve_issue_suggestion(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReviewIssueSuggestionRequest>,
    ) -> ServiceResult<api::IssueSuggestion> {
        let p = input.to_owned_message();
        self.change_suggestion(
            &ctx,
            &p.board_id,
            &p.issue_id,
            Command::Approve(p.id),
            p.idempotency_key.as_deref(),
        )
        .await
    }
    pub(in crate::rpc) async fn handle_dismiss_issue_suggestion(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReviewIssueSuggestionRequest>,
    ) -> ServiceResult<api::IssueSuggestion> {
        let p = input.to_owned_message();
        self.change_suggestion(
            &ctx,
            &p.board_id,
            &p.issue_id,
            Command::Dismiss(p.id),
            p.idempotency_key.as_deref(),
        )
        .await
    }
}
