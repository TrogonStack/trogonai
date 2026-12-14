use board_domain::github_automation::{
    AutomationIntent, AutomationReason, AutomationRule, EvaluationContext, IssueLinkRole, MaintainerAuthority,
    PendingVerification, PullRequestNumber, PullRequestObservation, RepositoryId, ReviewObservation, Settlement,
};

pub(super) fn save_rule(expected_revision: u64, rule: AutomationRule) -> AutomationIntent {
    AutomationIntent::SaveRule(board_domain::github_automation::SaveRule {
        expected_revision,
        rule,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn save_link(
    expected_revision: u64,
    issue_id: String,
    repository_id: RepositoryId,
    pull_number: PullRequestNumber,
    role: IssueLinkRole,
    confirmed: bool,
    authority: MaintainerAuthority,
    now_ms: u64,
) -> AutomationIntent {
    AutomationIntent::SaveLink(board_domain::github_automation::SaveLink {
        expected_revision,
        issue_id,
        repository_id,
        pull_number,
        role,
        confirmed,
        authority,
        now_ms,
    })
}

pub(super) fn revoke_link(
    issue_id: String,
    repository_id: RepositoryId,
    pull_number: PullRequestNumber,
    expected_revision: u64,
) -> AutomationIntent {
    AutomationIntent::RevokeLink(board_domain::github_automation::RevokeLink {
        issue_id,
        repository_id,
        pull_number,
        expected_revision,
    })
}

pub(super) fn observe_pull_request(
    observation: PullRequestObservation,
    context: EvaluationContext,
) -> AutomationIntent {
    AutomationIntent::ObservePullRequest {
        observation,
        context,
    }
}

pub(super) fn observe_review(review: ReviewObservation, context: EvaluationContext) -> AutomationIntent {
    AutomationIntent::ObserveReview { review, context }
}

pub(super) fn mark_verification_pending(
    pending: PendingVerification,
    context: EvaluationContext,
) -> AutomationIntent {
    AutomationIntent::MarkVerificationPending { pending, context }
}

pub(super) fn reevaluate(issue_id: Option<String>, context: EvaluationContext) -> AutomationIntent {
    AutomationIntent::Reevaluate { issue_id, context }
}

pub(super) fn settle(operation_id: String, outcome: Settlement, now_ms: u64) -> AutomationIntent {
    AutomationIntent::SettleTransition {
        operation_id,
        outcome,
        actor: String::new(),
        now_ms,
    }
}

pub(super) fn block(operation_id: String, reason: AutomationReason, now_ms: u64) -> AutomationIntent {
    AutomationIntent::BlockTransition {
        operation_id,
        reason,
        actor: String::new(),
        now_ms,
    }
}

pub(super) fn mark_notification_sent(notification_id: String) -> AutomationIntent {
    AutomationIntent::MarkNotificationSent { notification_id }
}
