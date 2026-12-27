use super::*;
use crate::rpc::{issue_relationships, missing};
use board_domain::board::Permission;
use board_runtime::access::Caller;
use board_runtime::issues::triage::{AcceptTriage, DuplicateTriage, TriageDecisionResult, TriageView};

pub(super) fn decision_out(value: board_domain::triage::TriageDecision) -> api::IssueTriageDecision {
    api::IssueTriageDecision {
        outcome: value.outcome.as_str().to_owned(),
        classification: value.classification.unwrap_or_default(),
        assignee: value.assignee.unwrap_or_default(),
        reason: value.reason.unwrap_or_default(),
        duplicate_of_issue_id: value.duplicate_of.unwrap_or_default(),
        decided_by: value.decided_by,
        decided_at_ms: value.decided_at_ms,
        issue_revision: value.issue_revision.unwrap_or_default(),
        ..Default::default()
    }
}

pub(super) fn triage_entry_out(value: board_domain::triage::TriageEntry) -> api::IssueTriageEntry {
    api::IssueTriageEntry {
        id: value.id,
        issue_id: value.issue_id,
        revision: value.revision,
        form_id: value.form_id,
        form_revision: value.form_revision,
        submission_id: value.submission_id,
        rule_id: value.rule_id.unwrap_or_default(),
        requested_reviewer: value.requested_reviewer.unwrap_or_default(),
        reviewer: value.reviewer.unwrap_or_default(),
        state: value.state.as_str().to_owned(),
        snoozed_until_ms: value.snoozed_until_ms.unwrap_or_default(),
        created_at_ms: value.created_at_ms,
        updated_at_ms: value.updated_at_ms,
        decision: value.decision.map(decision_out).into(),
        ..Default::default()
    }
}

fn result_out(value: TriageDecisionResult) -> api::IssueTriageDecisionResult {
    api::IssueTriageDecisionResult {
        entry: triage_entry_out(value.entry).into(),
        decision: decision_out(value.decision).into(),
        applied: value.applied,
        ..Default::default()
    }
}

impl Gateway {
    async fn triage_reviewer(
        &self,
        board: &str,
        channel: &board_domain::board::ChannelPath,
        id: &str,
    ) -> RpcResult<Option<Caller>> {
        let Some((caller, _)) = self.eligible_assignee(board, channel, id).await? else {
            return Ok(None);
        };
        let rights = self
            .store
            .channel_access(board, &caller.access, channel)
            .await
            .map_err(service_error)?
            .permissions;
        Ok((rights.contains(&Permission::Read)
            && (rights.contains(&Permission::Label) || rights.contains(&Permission::Manage)))
        .then_some(caller))
    }

    pub(in crate::rpc) async fn handle_get_issue_triage(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetIssueTriageRequest>,
    ) -> ServiceResult<api::IssueTriageEntry> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let entry = self
            .store
            .triage_for_issue_scoped(
                &p.board_id,
                &issue_relationships::RequestCallers(self, &ctx),
                &p.issue_id,
            )
            .await
            .map_err(service_error)?
            .ok_or_else(|| missing("triage entry not found"))?;
        Response::ok(triage_entry_out(entry))
    }

    pub(in crate::rpc) async fn handle_list_issue_triage(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ListIssueTriageRequest>,
    ) -> ServiceResult<api::IssueTriageEntries> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let view = TriageView::parse(&p.view).ok_or_else(|| invalid("triage view"))?;
        let entries = self
            .store
            .list_triage_entries_scoped(&p.board_id, &issue_relationships::RequestCallers(self, &ctx), view)
            .await
            .map_err(service_error)?
            .into_iter()
            .map(triage_entry_out)
            .collect();
        Response::ok(api::IssueTriageEntries {
            entries,
            ..Default::default()
        })
    }

    pub(in crate::rpc) async fn handle_take_issue_triage(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::TakeIssueTriageRequest>,
    ) -> ServiceResult<api::IssueTriageEntry> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let entry = Box::pin(self.store.take_triage_entry_scoped(
            &p.board_id,
            &issue_relationships::RequestCallers(self, &ctx),
            &p.entry_id,
            p.if_revision,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(triage_entry_out(entry))
    }

    pub(in crate::rpc) async fn handle_reassign_issue_triage(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReassignIssueTriageRequest>,
    ) -> ServiceResult<api::IssueTriageEntry> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let board = p.board_id.clone();
        let entry = Box::pin(self.store.reassign_triage_entry_scoped(
            &p.board_id,
            &issue_relationships::RequestCallers(self, &ctx),
            &p.entry_id,
            p.if_revision,
            &p.reviewer,
            |channel, id| {
                let board = board.clone();
                async move {
                    self.triage_reviewer(&board, &channel, &id)
                        .await
                        .map_err(anyhow::Error::from)
                }
            },
        ))
        .await
        .map_err(service_error)?;
        Response::ok(triage_entry_out(entry))
    }

    pub(in crate::rpc) async fn handle_accept_issue_triage(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::AcceptIssueTriageRequest>,
    ) -> ServiceResult<api::IssueTriageDecisionResult> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let board = p.board_id.clone();
        let result = Box::pin(self.store.accept_triage_entry_scoped(
            &p.board_id,
            &issue_relationships::RequestCallers(self, &ctx),
            AcceptTriage {
                entry_id: p.entry_id.clone(),
                expected: p.if_revision,
                classification: p.classification.clone(),
                assignee: p.assignee.clone(),
                key: p.idempotency_key.clone(),
            },
            |channel, id| {
                let board = board.clone();
                async move {
                    let Some((caller, _)) = self.eligible_assignee(&board, &channel, &id).await? else {
                        return Ok(None);
                    };
                    Ok(Some(caller.access.principal))
                }
            },
        ))
        .await
        .map_err(service_error)?;
        Response::ok(result_out(result))
    }

    pub(in crate::rpc) async fn handle_decline_issue_triage(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DeclineIssueTriageRequest>,
    ) -> ServiceResult<api::IssueTriageDecisionResult> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let result = Box::pin(self.store.decline_triage_entry_scoped(
            &p.board_id,
            &issue_relationships::RequestCallers(self, &ctx),
            &p.entry_id,
            p.if_revision,
            &p.reason,
            p.idempotency_key.as_deref(),
        ))
        .await
        .map_err(service_error)?;
        Response::ok(result_out(result))
    }

    pub(in crate::rpc) async fn handle_duplicate_issue_triage(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::DuplicateIssueTriageRequest>,
    ) -> ServiceResult<api::IssueTriageDecisionResult> {
        let p = input.to_owned_message();
        let who = self.caller(&ctx, &p.board_id).await?;
        let result = Box::pin(self.store.duplicate_triage_entry(
            &p.board_id,
            &issue_relationships::RequestCallers(self, &ctx),
            &who,
            DuplicateTriage {
                entry_id: p.entry_id.clone(),
                expected: p.if_revision,
                target: p.target.clone(),
                key: p.idempotency_key.clone(),
            },
        ))
        .await
        .map_err(service_error)?;
        Response::ok(result_out(result))
    }

    pub(in crate::rpc) async fn handle_snooze_issue_triage(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SnoozeIssueTriageRequest>,
    ) -> ServiceResult<api::IssueTriageEntry> {
        let p = input.to_owned_message();
        self.caller(&ctx, &p.board_id).await?;
        let entry = Box::pin(self.store.snooze_triage_entry_scoped(
            &p.board_id,
            &issue_relationships::RequestCallers(self, &ctx),
            &p.entry_id,
            p.if_revision,
            p.until_ms,
        ))
        .await
        .map_err(service_error)?;
        Response::ok(triage_entry_out(entry))
    }
}
