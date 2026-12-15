use super::{Gateway, RpcResult, api, invalid, service_error};
use board_domain::issue::IssueStatus;
use board_runtime::github_automation::{
    AuditEntry, AutomationRule, GitHubAutomationSnapshot, IssueLink, NotificationRecord, PendingVerification,
    PullRequestFacts, RepositoryId, RevokeGitHubAutomationLink, RuleTargetReference, SaveGitHubAutomationLink,
    WorkflowTarget,
};
use connectrpc::{RequestContext, Response, ServiceRequest, ServiceResult};

fn status_in(value: buffa::EnumValue<api::IssueStatus>) -> RpcResult<IssueStatus> {
    match value.as_known() {
        Some(api::IssueStatus::Backlog) => Ok(IssueStatus::Backlog),
        Some(api::IssueStatus::Todo) => Ok(IssueStatus::Todo),
        Some(api::IssueStatus::InProgress) => Ok(IssueStatus::InProgress),
        Some(api::IssueStatus::InReview) => Ok(IssueStatus::InReview),
        Some(api::IssueStatus::Done) => Ok(IssueStatus::Done),
        Some(api::IssueStatus::NotPlanned) => Ok(IssueStatus::NotPlanned),
        _ => Err(invalid("automation target must use a non-duplicate base status")),
    }
}

fn status_out(value: &IssueStatus) -> api::IssueStatus {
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

fn target_in(value: Option<api::GitHubWorkflowTarget>) -> RpcResult<WorkflowTarget> {
    let target = value.ok_or_else(|| invalid("workflow target is required"))?;
    Ok(WorkflowTarget {
        base_status: status_in(target.base_status)?,
        step_id: target.step_id,
    })
}

fn target_out(value: &WorkflowTarget) -> api::GitHubWorkflowTarget {
    api::GitHubWorkflowTarget {
        base_status: status_out(&value.base_status).into(),
        step_id: value.step_id.clone(),
        ..Default::default()
    }
}

fn rule_in(value: api::GitHubAutomationRule) -> RpcResult<AutomationRule> {
    let repository_id = RepositoryId::new(value.repository_id).ok_or_else(|| invalid("repository id"))?;
    Ok(AutomationRule {
        id: value.id,
        enabled: value.enabled,
        integration_id: value.integration_id,
        repository_id,
        allowed_base_branch: value.allowed_base_branch,
        required_approvals: value.required_approvals,
        draft_target: target_in(value.draft_target.into_option())?,
        review_target: target_in(value.review_target.into_option())?,
        merge_target: target_in(value.merge_target.into_option())?,
        revision: value.revision,
    })
}

fn rule_out(value: &AutomationRule) -> api::GitHubAutomationRule {
    api::GitHubAutomationRule {
        id: value.id.clone(),
        enabled: value.enabled,
        integration_id: value.integration_id.clone(),
        repository_id: value.repository_id.get(),
        allowed_base_branch: value.allowed_base_branch.clone(),
        required_approvals: value.required_approvals,
        draft_target: buffa::MessageField::some(target_out(&value.draft_target)),
        review_target: buffa::MessageField::some(target_out(&value.review_target)),
        merge_target: buffa::MessageField::some(target_out(&value.merge_target)),
        revision: value.revision,
        ..Default::default()
    }
}

fn link_out(value: &IssueLink) -> api::GitHubIssueLink {
    api::GitHubIssueLink {
        issue_id: value.issue_id.clone(),
        repository_id: value.repository_id.get(),
        pull_number: value.pull_number.get(),
        role: value.role.as_str().into(),
        confirmed: value.confirmed,
        confirmed_by: value.confirmed_by.actor.clone(),
        confirmed_at_ms: value.confirmed_at_ms,
        rule_version: value.rule_version,
        revision: value.revision,
        ..Default::default()
    }
}

fn audit_out(value: &AuditEntry) -> api::GitHubAutomationAudit {
    api::GitHubAutomationAudit {
        sequence: value.sequence,
        issue_id: value.issue_id.clone(),
        repository_id: value.repository_id.get(),
        pull_number: value.pull_number.get(),
        rule_version: value.rule_version,
        trigger: value.trigger.as_str().into(),
        outcome: value.outcome.as_str().into(),
        reason: value.reason.map_or("", |reason| reason.as_str()).into(),
        previous_status: value.previous_status.as_ref().map(|status| status_out(status).into()),
        resulting_status: value.resulting_status.as_ref().map(|status| status_out(status).into()),
        step_id: value.step_id.clone(),
        previous_step_id: value.previous_step_id.clone(),
        resulting_step_id: value.resulting_step_id.clone(),
        actor: value.actor.clone(),
        delivery_id: value.delivery_id.clone(),
        observed_at_ms: value.observed_at_ms,
        recorded_at_ms: value.recorded_at_ms,
        ..Default::default()
    }
}

fn pull_out(value: &PullRequestFacts) -> api::GitHubPullRequestObservation {
    api::GitHubPullRequestObservation {
        repository_id: value.repository_id.get(),
        pull_number: value.number.get(),
        state: value.state.clone(),
        draft: value.draft,
        merged: value.merged,
        base_branch: value.base_branch.clone(),
        head_sha: value.head_sha.clone(),
        merge_commit_sha: value.merge_commit_sha.clone(),
        trigger: value.last_trigger.as_str().into(),
        updated_at_ms: value.updated_at.timestamp_millis().max(0) as u64,
        delivery_id: value.order.delivery_id.clone(),
        ..Default::default()
    }
}

fn pending_out(value: &PendingVerification) -> api::GitHubPendingVerification {
    api::GitHubPendingVerification {
        repository_id: value.repository_id.get(),
        pull_number: value.number.get(),
        reason: value.reason.clone(),
        delivery_id: value.delivery_id.clone(),
        observed_at_ms: value.observed_at_ms,
        ..Default::default()
    }
}

fn notification_out(value: &NotificationRecord) -> api::GitHubAutomationNotification {
    api::GitHubAutomationNotification {
        id: value.id.clone(),
        issue_id: value.issue_id.clone(),
        assignee: value.assignee.clone(),
        repository_id: value.repository_id.get(),
        pull_number: value.pull_number.get(),
        reason: value.reason.as_str().into(),
        sent: value.sent,
        created_at_ms: value.created_at_ms,
        ..Default::default()
    }
}

fn reference_out(value: &RuleTargetReference) -> api::GitHubAutomationRuleTargetReference {
    api::GitHubAutomationRuleTargetReference {
        rule_id: value.rule_id.clone(),
        transition: value.transition.clone(),
        base_status: status_out(&value.base_status).into(),
        step_id: value.step_id.clone(),
        ..Default::default()
    }
}

fn snapshot_out(value: GitHubAutomationSnapshot) -> api::GitHubAutomationSnapshot {
    api::GitHubAutomationSnapshot {
        rule: value.rule.as_ref().map(rule_out).into(),
        links: value.links.iter().map(link_out).collect(),
        pull_requests: value.pull_requests.iter().map(pull_out).collect(),
        pending_verifications: value.pending_verifications.iter().map(pending_out).collect(),
        audits: value.audits.iter().map(audit_out).collect(),
        notifications: value.notifications.iter().map(notification_out).collect(),
        target_references: value.target_references.iter().map(reference_out).collect(),
        ..Default::default()
    }
}

impl Gateway {
    pub(super) async fn handle_get_git_hub_automation(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::GetGitHubAutomationRequest>,
    ) -> ServiceResult<api::GitHubAutomationSnapshot> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let snapshot = self
            .store
            .github_automation_snapshot(&p.board_id, &caller)
            .await
            .map_err(service_error)?;
        Response::ok(snapshot_out(snapshot))
    }

    pub(super) async fn handle_save_git_hub_automation_rule(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SaveGitHubAutomationRuleRequest>,
    ) -> ServiceResult<api::GitHubAutomationRule> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let rule = p
            .rule
            .into_option()
            .ok_or_else(|| invalid("automation rule is required"))?;
        let rule = self
            .store
            .save_github_automation_rule(&p.board_id, &caller, p.if_revision, rule_in(rule)?)
            .await
            .map_err(service_error)?;
        Response::ok(rule_out(&rule))
    }

    pub(super) async fn handle_save_git_hub_issue_link(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::SaveGitHubIssueLinkRequest>,
    ) -> ServiceResult<api::GitHubIssueLink> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let link = self
            .store
            .save_github_automation_link(
                &p.board_id,
                &caller,
                SaveGitHubAutomationLink {
                    expected_revision: p.if_revision,
                    issue_id: p.issue_id,
                    repository_id: p.repository_id,
                    pull_number: p.pull_number,
                    role: p.role,
                    confirmed: p.confirmed,
                },
            )
            .await
            .map_err(service_error)?;
        Response::ok(link_out(&link))
    }

    pub(super) async fn handle_revoke_git_hub_issue_link(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::RevokeGitHubIssueLinkRequest>,
    ) -> ServiceResult<api::GitHubAutomationRevoked> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        self.store
            .revoke_github_automation_link(
                &p.board_id,
                &caller,
                RevokeGitHubAutomationLink {
                    expected_revision: p.if_revision,
                    issue_id: p.issue_id,
                    repository_id: p.repository_id,
                    pull_number: p.pull_number,
                },
            )
            .await
            .map_err(service_error)?;
        Response::ok(api::GitHubAutomationRevoked::default())
    }

    pub(super) async fn handle_reevaluate_git_hub_automation(
        &self,
        ctx: RequestContext,
        input: ServiceRequest<'_, api::ReevaluateGitHubAutomationRequest>,
    ) -> ServiceResult<api::GitHubAutomationSnapshot> {
        let p = input.to_owned_message();
        let caller = self.caller(&ctx, &p.board_id).await?;
        let snapshot = self
            .store
            .reevaluate_github_automation(&p.board_id, &caller, p.issue_id.as_deref())
            .await
            .map_err(service_error)?;
        Response::ok(snapshot_out(snapshot))
    }
}
