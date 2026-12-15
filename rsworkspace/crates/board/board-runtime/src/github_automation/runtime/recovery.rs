use std::collections::BTreeSet;

use anyhow::Error;
use board_domain::github_automation::{
    AutomationAccess, AutomationReason, AutomationRule, AutomationTransition, BoardWorkflowTargetMapper,
    GitHubAutomationState, IssueAutomationFacts, IssueLink, IssueLinkRole, NotificationRecord, OperationState,
    PullRequestFacts, PullRequestNumber, RepositoryId, TransitionOperation, WorkflowTarget, WorkflowTargetMapper,
    pull_key,
};
use board_domain::issue::{IssueError, IssueStatus};

use board_domain::workflow::Workflow;
use board_domain::workflow_step::WorkflowStepId;

use super::AccessError;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct RecoveryScope {
    issue_ids: BTreeSet<String>,
    pull_keys: Option<BTreeSet<String>>,
    all_issues: bool,
}

impl RecoveryScope {
    pub(super) fn all() -> Self {
        Self {
            all_issues: true,
            ..Self::default()
        }
    }

    pub(super) fn for_issue(issue_id: &str) -> Self {
        Self {
            issue_ids: BTreeSet::from([issue_id.to_owned()]),
            ..Self::default()
        }
    }

    pub(super) fn for_pull(
        state: &GitHubAutomationState,
        repository_id: RepositoryId,
        number: PullRequestNumber,
        actor: &str,
    ) -> Self {
        let pull = pull_key(repository_id, number);
        let mut issue_ids: BTreeSet<String> = state.links_for_pull(&pull).map(|link| link.issue_id.clone()).collect();
        issue_ids.extend(
            state
                .operations
                .values()
                .filter(|operation| {
                    operation.actor == actor
                        && operation.repository_id == repository_id
                        && operation.pull_number == number
                })
                .map(|operation| operation.issue_id.clone()),
        );
        issue_ids.extend(
            state
                .notifications
                .values()
                .filter(|notification| {
                    notification.repository_id == repository_id && notification.pull_number == number
                })
                .map(|notification| notification.issue_id.clone()),
        );
        Self {
            issue_ids,
            pull_keys: Some(BTreeSet::from([pull])),
            all_issues: false,
        }
    }

    pub(super) fn includes_issue(&self, issue_id: &str) -> bool {
        self.all_issues || self.issue_ids.contains(issue_id)
    }

    pub(super) fn includes_notification(&self, notification: &NotificationRecord) -> bool {
        self.includes_issue(&notification.issue_id)
            && self
                .pull_keys
                .as_ref()
                .is_none_or(|pulls| pulls.contains(&pull_key(notification.repository_id, notification.pull_number)))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum RecoveryDecision {
    Apply,
    Skip(AutomationReason),
    Block(AutomationReason),
    Defer,
}

pub(super) struct RecoveryContext<'a> {
    pub(super) workflow: Workflow,
    pub(super) state: &'a GitHubAutomationState,
    pub(super) rule: Option<&'a AutomationRule>,
    pub(super) link: Option<&'a IssueLink>,
    pub(super) issue: Option<IssueAutomationFacts>,
    pub(super) issue_denied: bool,
    pub(super) access: AutomationAccess,
    pub(super) maintainer_access: bool,
    pub(super) repository_bound: bool,
    pub(super) caller_actor: &'a str,
}

pub(super) fn decide(operation: &TransitionOperation, context: RecoveryContext<'_>) -> RecoveryDecision {
    if operation.state != OperationState::Pending || operation.blocked_reason.is_some() {
        return RecoveryDecision::Defer;
    }
    if operation.actor != context.caller_actor {
        return RecoveryDecision::Defer;
    }
    let Some(rule) = context.rule else {
        return RecoveryDecision::Skip(AutomationReason::NoConfirmedLink);
    };
    if !rule.enabled {
        return RecoveryDecision::Skip(AutomationReason::AutomationDisabled);
    }
    if rule.id != operation.rule_id || rule.repository_id != operation.repository_id {
        return RecoveryDecision::Skip(AutomationReason::StaleObservation);
    }
    let Some(link) = context.link else {
        return RecoveryDecision::Skip(AutomationReason::LinkUnconfirmed);
    };
    if !link.confirmed
        || link.issue_id != operation.issue_id
        || link.repository_id != operation.repository_id
        || link.pull_number != operation.pull_number
    {
        return RecoveryDecision::Skip(AutomationReason::LinkUnconfirmed);
    }
    if operation.target.base_status == IssueStatus::Done && link.role != IssueLinkRole::Closing {
        return RecoveryDecision::Skip(AutomationReason::NoConfirmedLink);
    }
    if !context.repository_bound {
        return RecoveryDecision::Skip(AutomationReason::RepositoryNotBound);
    }
    if context.issue_denied {
        return RecoveryDecision::Block(AutomationReason::PermissionChanged);
    }
    let Some(issue) = context.issue.as_ref() else {
        return RecoveryDecision::Skip(AutomationReason::IssueUnavailable);
    };
    if !context.access.can_read || !context.access.can_manage || !context.maintainer_access {
        return RecoveryDecision::Block(AutomationReason::PermissionChanged);
    }

    let Some(facts) = context
        .state
        .pull_requests
        .get(&pull_key(operation.repository_id, operation.pull_number))
    else {
        return RecoveryDecision::Skip(AutomationReason::PendingVerification);
    };
    let Some(action) = current_action(facts) else {
        return RecoveryDecision::Skip(AutomationReason::StaleObservation);
    };
    let Some(target) = target_for(rule, action) else {
        return RecoveryDecision::Skip(AutomationReason::StaleObservation);
    };
    if target.base_status != operation.target.base_status {
        return RecoveryDecision::Skip(AutomationReason::StaleObservation);
    }
    if let Some(planned) = &operation.target.step_id {
        let mapper = BoardWorkflowTargetMapper {
            workflow: &context.workflow,
        };
        let previous = operation
            .previous_step_id
            .as_deref()
            .and_then(|id| WorkflowStepId::parse(id).ok());
        let Ok(Some(resolved)) = mapper.resolve(target, &operation.previous_status, previous.as_ref()) else {
            return RecoveryDecision::Skip(AutomationReason::TargetUnavailable);
        };
        if resolved.step_id.as_ref().map(WorkflowStepId::as_str) != Some(planned.as_str()) {
            return RecoveryDecision::Skip(AutomationReason::StaleObservation);
        }
    }
    if !issue.is_open() {
        return RecoveryDecision::Skip(AutomationReason::IssueClosed);
    }
    if facts.base_branch != rule.allowed_base_branch {
        return RecoveryDecision::Skip(AutomationReason::BranchExcluded);
    }
    if action == AutomationTransition::Merged {
        let closing: Vec<_> = context.state.closing_links_for_issue(&operation.issue_id).collect();
        if closing.is_empty() {
            return RecoveryDecision::Skip(AutomationReason::NoConfirmedLink);
        }
        for closing_link in closing {
            let Some(facts) = context.state.pull_requests.get(&closing_link.pull_key()) else {
                return RecoveryDecision::Skip(AutomationReason::PendingVerification);
            };
            if facts.base_branch != rule.allowed_base_branch {
                return RecoveryDecision::Skip(AutomationReason::BranchExcluded);
            }
            if !facts.merged {
                return RecoveryDecision::Skip(AutomationReason::WaitingForClosingPullRequests);
            }
            let approved = context
                .state
                .approved_reviewers(&closing_link.pull_key(), &facts.head_sha)
                .len() as u32;
            if approved < rule.required_approvals {
                return RecoveryDecision::Skip(AutomationReason::ApprovalMissing);
            }
        }
    }
    if link.manual_override {
        return RecoveryDecision::Skip(AutomationReason::ManualOverride);
    }
    if link.completion_operation_id.is_some() {
        return RecoveryDecision::Skip(AutomationReason::AlreadyApplied);
    }
    if operation.rule_version != rule.revision {
        return RecoveryDecision::Skip(AutomationReason::StaleObservation);
    }
    RecoveryDecision::Apply
}

fn current_action(facts: &PullRequestFacts) -> Option<AutomationTransition> {
    if facts.merged {
        Some(AutomationTransition::Merged)
    } else if facts.state == "closed" {
        None
    } else if facts.draft {
        Some(AutomationTransition::ConvertedToDraft)
    } else {
        Some(AutomationTransition::ReadyForReview)
    }
}

fn target_for(rule: &AutomationRule, action: AutomationTransition) -> Option<&WorkflowTarget> {
    match action {
        AutomationTransition::Merged => Some(&rule.merge_target),
        AutomationTransition::DraftOpened | AutomationTransition::ConvertedToDraft => Some(&rule.draft_target),
        AutomationTransition::ReadyForReview | AutomationTransition::Reopened => Some(&rule.review_target),
        _ => None,
    }
}

pub(super) fn is_missing(error: &Error) -> bool {
    error
        .chain()
        .any(|cause| matches!(cause.downcast_ref::<IssueError>(), Some(IssueError::Missing)))
}

pub(super) fn is_access_denied(error: &Error) -> bool {
    error
        .chain()
        .any(|cause| matches!(cause.downcast_ref::<AccessError>(), Some(AccessError::Denied)))
}

pub(super) fn is_unavailable(error: &Error) -> bool {
    is_missing(error) || is_access_denied(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn storage_errors_are_not_missing_issues() {
        let storage = Error::msg("jetstream unavailable");
        assert!(!is_missing(&storage));
        assert!(!is_unavailable(&storage));
    }
}
