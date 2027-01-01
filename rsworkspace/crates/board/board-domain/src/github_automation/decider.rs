use std::collections::BTreeSet;

use chrono::DateTime;

use trogon_decider::{Active, Decider, Decision, Events, WritePrecondition};

use crate::issue::IssueStatus;

use super::model::*;
use super::state::{GitHubAutomationEvent, GitHubAutomationState};

#[derive(Clone, Debug)]
pub struct GitHubAutomationCommand {
    board: String,
    intent: AutomationIntent,
}

impl GitHubAutomationCommand {
    pub fn new(board: impl Into<String>, intent: AutomationIntent) -> Result<Self, GitHubAutomationError> {
        if let AutomationIntent::SaveRule(input) = &intent {
            input.rule.validate()?;
        }
        Ok(Self {
            board: board.into(),
            intent,
        })
    }
}

impl Decider for GitHubAutomationCommand {
    type StreamId = str;
    type State = GitHubAutomationState;
    type Event = GitHubAutomationEvent;
    type DecideError = GitHubAutomationError;
    const WRITE_PRECONDITION: WritePrecondition = WritePrecondition::StreamUnchanged;

    fn stream_id(&self) -> &str {
        &self.board
    }

    fn decide(state: Active<Self::State>, command: &Self) -> Result<Decision<Self>, Self::DecideError> {
        let state = state.into_state();
        let events = match &command.intent {
            AutomationIntent::SaveRule(input) => save_rule(state, input)?,
            AutomationIntent::SaveLink(input) => save_link(state, input)?,
            AutomationIntent::RevokeLink(input) => revoke_link(state, input)?,
            AutomationIntent::ObservePullRequest { observation, context } => {
                observe_pull_request(state, observation, context)?
            }
            AutomationIntent::ObserveReview { review, context } => observe_review(state, review, context)?,
            AutomationIntent::MarkVerificationPending { pending, context } => mark_pending(state, pending, context),
            AutomationIntent::Reevaluate { issue_id, context } => reevaluate(state, issue_id.as_deref(), context)?,
            AutomationIntent::SettleTransition {
                operation_id,
                outcome,
                actor: _,
                now_ms,
            } => settle(state, operation_id, outcome, *now_ms)?,
            AutomationIntent::BlockTransition {
                operation_id,
                reason,
                actor: _,
                now_ms,
            } => block(state, operation_id, *reason, *now_ms)?,
            AutomationIntent::MarkNotificationSent { notification_id } => {
                mark_notification_sent(state, notification_id)?
            }
        };
        let events = Events::from_vec(events).ok_or(GitHubAutomationError::AlreadyApplied)?;
        Ok(Decision::events(events))
    }
}

fn save_rule(
    state: &GitHubAutomationState,
    input: &SaveRule,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let current = state.rule().map_or(0, |rule| rule.revision);
    if input.expected_revision != current {
        return Err(GitHubAutomationError::RuleConflict);
    }
    let mut rule = input.rule.clone();
    rule.revision = current
        .checked_add(1)
        .ok_or(GitHubAutomationError::Invalid("automation rule revision"))?;
    if state.rule() == Some(&rule) {
        return Err(GitHubAutomationError::AlreadyApplied);
    }
    Ok(vec![GitHubAutomationEvent::RuleSaved(rule)])
}

fn save_link(
    state: &GitHubAutomationState,
    input: &SaveLink,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let key = link_key(input.repository_id, input.pull_number, &input.issue_id);
    let current = state.links().get(&key);
    let current_revision = current.map_or(0, |link| link.revision);
    if input.expected_revision != current_revision {
        return Err(GitHubAutomationError::LinkConflict);
    }
    let rule_version = state.rule().map_or(0, |rule| rule.revision);
    let confirmed_at_ms = match current {
        Some(link) if link.confirmed && input.confirmed => link.confirmed_at_ms,
        _ if input.confirmed => input.now_ms,
        _ => 0,
    };
    let link = IssueLink {
        issue_id: input.issue_id.clone(),
        repository_id: input.repository_id,
        pull_number: input.pull_number,
        role: input.role,
        confirmed: input.confirmed,
        confirmed_by: input.authority.clone(),
        confirmed_at_ms,
        rule_version,
        revision: state
            .sequence()
            .checked_add(1)
            .ok_or(GitHubAutomationError::Invalid("automation link revision"))?,
        manual_override: current.is_some_and(|link| link.manual_override) && !input.confirmed,
        completion_operation_id: current.and_then(|link| link.completion_operation_id.clone()),
    };
    if current == Some(&link) {
        return Err(GitHubAutomationError::AlreadyApplied);
    }
    Ok(vec![GitHubAutomationEvent::LinkSaved(link)])
}

fn revoke_link(
    state: &GitHubAutomationState,
    input: &RevokeLink,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let key = link_key(input.repository_id, input.pull_number, &input.issue_id);
    let link = state.links().get(&key).ok_or(GitHubAutomationError::LinkMissing)?;
    if link.revision != input.expected_revision {
        return Err(GitHubAutomationError::LinkConflict);
    }
    Ok(vec![GitHubAutomationEvent::LinkRevoked { key }])
}

fn observe_pull_request(
    state: &GitHubAutomationState,
    observation: &PullRequestObservation,
    context: &EvaluationContext,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let key = observation.key();
    let current = state.pull_requests().get(&key);
    let duplicate = current.is_some_and(|facts| facts.last_fingerprint == observation.fingerprint());
    let accepted = !duplicate && current.is_none_or(|facts| facts.accepts(observation));
    let observed = accepted.then(|| PullRequestFacts::from(observation));
    let clear_pending = accepted && state.pending_verifications().contains_key(&key);
    let mut planner = Planner {
        preceding: u64::from(accepted) + u64::from(clear_pending),
        ..Planner::default()
    };
    for link in state.links_for_pull(&key) {
        if accepted || duplicate {
            evaluate_link(
                &mut planner,
                state,
                link,
                observation.trigger,
                observed.as_ref().or(current),
                context,
            );
        } else {
            planner.audit(
                state,
                link,
                state.rule().map_or(0, |rule| rule.revision),
                observation.trigger,
                AuditOutcome::Skipped,
                Some(AutomationReason::StaleObservation),
                None,
                None,
                None,
                context,
                &observation.delivery_id,
                observation.updated_at,
                &format!("stale:{}", observation.fingerprint()),
            );
        }
    }
    let Some(facts) = observed else {
        return Ok(planner.events);
    };
    let mut events = vec![GitHubAutomationEvent::PullRequestObserved(facts)];
    if clear_pending {
        events.push(GitHubAutomationEvent::VerificationPendingCleared { pull: key });
    }
    events.extend(planner.events);
    Ok(events)
}

fn observe_review(
    state: &GitHubAutomationState,
    review: &ReviewObservation,
    context: &EvaluationContext,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let key = review.key();
    if state.review(&key, &review.reviewer).is_some_and(|current| {
        if current.review_id == review.review_id {
            // Dismissal is terminal for a submitted review, even on redelivery.
            current.state == ReviewState::Dismissed || review.state != ReviewState::Dismissed
        } else {
            (review.submitted_at, review.review_id) < (current.submitted_at, current.review_id)
        }
    }) {
        return Err(GitHubAutomationError::AlreadyApplied);
    }
    let mut planner = Planner::default();
    planner.events.push(GitHubAutomationEvent::ReviewObserved {
        pull: key.clone(),
        review: ReviewFact::from(review),
    });
    let trigger = match review.state {
        ReviewState::Dismissed => AutomationTransition::ReviewDismissed,
        _ => AutomationTransition::ReviewSubmitted,
    };
    let facts = state.pull_requests().get(&key);
    for link in state.links_for_pull(&key) {
        if facts.is_none() {
            planner.pending(state, link, &review.delivery_id, context, review.submitted_at);
            continue;
        }
        evaluate_link(&mut planner, state, link, trigger, facts, context);
    }
    Ok(planner.events)
}

fn mark_pending(
    state: &GitHubAutomationState,
    pending: &PendingVerification,
    context: &EvaluationContext,
) -> Vec<GitHubAutomationEvent> {
    let mut planner = Planner::default();
    planner
        .events
        .push(GitHubAutomationEvent::VerificationPendingRecorded(pending.clone()));
    let key = pending.key();
    for link in state.links_for_pull(&key) {
        planner.audit(
            state,
            link,
            state.rule().map_or(0, |rule| rule.revision),
            AutomationTransition::Reevaluation,
            AuditOutcome::PendingVerification,
            Some(AutomationReason::PendingVerification),
            None,
            None,
            None,
            context,
            &pending.delivery_id,
            timestamp(context.now_ms),
            &format!("pending:{}", pending.reason),
        );
    }
    planner.events
}

fn reevaluate(
    state: &GitHubAutomationState,
    issue_id: Option<&str>,
    context: &EvaluationContext,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let mut planner = Planner::default();
    let mut evaluations = Vec::new();
    let mut pending_audits = Vec::new();
    let mut visited = BTreeSet::new();
    // Links are indexed in link-key order. Each pull can appear under several issues.
    for link in state
        .links()
        .values()
        .filter(|link| issue_id.is_none_or(|id| link.issue_id == id))
    {
        let key = link.pull_key();
        let first = visited.insert((link.repository_id, link.pull_number));
        let Some(facts) = state.pull_requests().get(&key) else {
            let pending = PendingVerification {
                repository_id: link.repository_id,
                number: link.pull_number,
                reason: "current pull request state has not been observed".into(),
                delivery_id: format!("re-evaluate:{}", link.key()),
                observed_at_ms: context.now_ms,
            };
            pending_audits.push((link, pending.delivery_id.clone()));
            // A previous link's delivery id differs even when both links target the same pull.
            if !first || state.pending_verifications().get(&key) != Some(&pending) {
                planner
                    .events
                    .push(GitHubAutomationEvent::VerificationPendingRecorded(pending));
            }
            continue;
        };
        if first && state.pending_verifications().contains_key(&key) {
            planner
                .events
                .push(GitHubAutomationEvent::VerificationPendingCleared { pull: key });
        }
        evaluations.push((link, facts));
    }
    for (link, delivery_id) in pending_audits {
        planner.pending(state, link, &delivery_id, context, timestamp(context.now_ms));
    }
    for (link, facts) in evaluations {
        evaluate_link(
            &mut planner,
            state,
            link,
            AutomationTransition::Reevaluation,
            Some(facts),
            context,
        );
    }
    Ok(planner.events)
}

fn settle(
    state: &GitHubAutomationState,
    operation_id: &str,
    outcome: &Settlement,
    now_ms: u64,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let operation = state
        .operations()
        .get(operation_id)
        .ok_or(GitHubAutomationError::OperationMissing)?;
    if operation.state != OperationState::Pending {
        return Err(GitHubAutomationError::AlreadyApplied);
    }
    let (settled_state, reason, revision, previous_step_id, resulting_step_id) = match outcome {
        Settlement::Applied {
            issue_revision,
            previous_step_id,
            resulting_step_id,
        } => (
            OperationState::Applied,
            None,
            Some(*issue_revision),
            previous_step_id.clone(),
            resulting_step_id.clone(),
        ),
        Settlement::Skipped { reason } => (OperationState::Skipped, Some(*reason), None, None, None),
    };
    let mut planner = Planner::default();
    planner.events.push(GitHubAutomationEvent::TransitionSettled {
        operation_id: operation_id.to_owned(),
        state: settled_state,
        reason,
        resulting_issue_revision: revision,
        previous_step_id,
        resulting_step_id,
        settled_at_ms: now_ms,
    });
    planner.operation_audit(state, operation, outcome, now_ms);
    Ok(planner.events)
}

fn block(
    state: &GitHubAutomationState,
    operation_id: &str,
    reason: AutomationReason,
    now_ms: u64,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let operation = state
        .operations()
        .get(operation_id)
        .ok_or(GitHubAutomationError::OperationMissing)?;
    if operation.state != OperationState::Pending {
        return Err(GitHubAutomationError::AlreadyApplied);
    }
    if operation.blocked_reason == Some(reason) {
        return Err(GitHubAutomationError::AlreadyApplied);
    }
    Ok(vec![
        GitHubAutomationEvent::TransitionBlocked {
            operation_id: operation_id.to_owned(),
            reason,
            blocked_at_ms: now_ms,
        },
        GitHubAutomationEvent::AuditRecorded(AuditEntry {
            sequence: state.sequence().saturating_add(2),
            issue_id: operation.issue_id.clone(),
            repository_id: operation.repository_id,
            pull_number: operation.pull_number,
            rule_version: operation.rule_version,
            trigger: operation.trigger,
            outcome: AuditOutcome::Skipped,
            reason: Some(reason),
            previous_status: Some(operation.previous_status.clone()),
            resulting_status: None,
            step_id: operation.target.step_id.clone(),
            previous_step_id: operation.previous_step_id.clone(),
            resulting_step_id: None,
            actor: operation.actor.clone(),
            delivery_id: operation.delivery_id.clone(),
            observed_at_ms: operation.observed_at_ms,
            recorded_at_ms: now_ms,
            dedupe_key: format!("operation-blocked:{operation_id}:{}", reason.as_str()),
        }),
    ])
}

fn mark_notification_sent(
    state: &GitHubAutomationState,
    notification_id: &str,
) -> Result<Vec<GitHubAutomationEvent>, GitHubAutomationError> {
    let notification = state
        .notifications()
        .get(notification_id)
        .ok_or(GitHubAutomationError::NotificationMissing)?;
    if notification.sent {
        return Err(GitHubAutomationError::AlreadyApplied);
    }
    Ok(vec![GitHubAutomationEvent::NotificationSent {
        notification_id: notification_id.to_owned(),
    }])
}

#[derive(Default)]
struct Planner {
    preceding: u64,
    events: Vec<GitHubAutomationEvent>,
    audits: BTreeSet<String>,
    notifications: BTreeSet<String>,
    operations: BTreeSet<String>,
}

impl Planner {
    fn next_sequence(&self, state: &GitHubAutomationState) -> u64 {
        state
            .sequence()
            .saturating_add(self.preceding + self.events.len() as u64 + 1)
    }

    #[allow(clippy::too_many_arguments)]
    fn audit(
        &mut self,
        state: &GitHubAutomationState,
        link: &IssueLink,
        rule_version: u64,
        trigger: AutomationTransition,
        outcome: AuditOutcome,
        reason: Option<AutomationReason>,
        previous_status: Option<IssueStatus>,
        resulting_status: Option<IssueStatus>,
        step_id: Option<String>,
        context: &EvaluationContext,
        delivery_id: &str,
        observed_at: DateTime<chrono::Utc>,
        dedupe: &str,
    ) {
        if state.has_audit(dedupe) || !self.audits.insert(dedupe.to_owned()) {
            return;
        }
        let current_step_id = context
            .issues
            .get(&link.issue_id)
            .and_then(|issue| issue.workflow_step_id.as_ref())
            .map(ToString::to_string);
        let resulting_step_id = (outcome == AuditOutcome::Applied).then(|| step_id.clone()).flatten();
        self.events.push(GitHubAutomationEvent::AuditRecorded(AuditEntry {
            sequence: self.next_sequence(state),
            issue_id: link.issue_id.clone(),
            repository_id: link.repository_id,
            pull_number: link.pull_number,
            rule_version,
            trigger,
            outcome,
            reason,
            previous_status,
            resulting_status,
            step_id,
            previous_step_id: current_step_id,
            resulting_step_id,
            actor: context.actor.clone(),
            delivery_id: delivery_id.to_owned(),
            observed_at_ms: observed_at.timestamp_millis().max(0) as u64,
            recorded_at_ms: context.now_ms,
            dedupe_key: dedupe.to_owned(),
        }));
    }

    fn pending(
        &mut self,
        state: &GitHubAutomationState,
        link: &IssueLink,
        delivery_id: &str,
        context: &EvaluationContext,
        observed_at: DateTime<chrono::Utc>,
    ) {
        self.audit(
            state,
            link,
            state.rule().map_or(0, |rule| rule.revision),
            AutomationTransition::Reevaluation,
            AuditOutcome::PendingVerification,
            Some(AutomationReason::PendingVerification),
            None,
            None,
            None,
            context,
            delivery_id,
            observed_at,
            &format!("pending:{}:{}", link.key(), delivery_id),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn notification(
        &mut self,
        state: &GitHubAutomationState,
        link: &IssueLink,
        assignee: &str,
        reason: AutomationReason,
        context: &EvaluationContext,
        observed_at: DateTime<chrono::Utc>,
        dedupe: String,
    ) {
        if state
            .notifications()
            .values()
            .any(|notification| notification.dedupe_key == dedupe)
            || !self.notifications.insert(dedupe.clone())
        {
            return;
        }
        self.events
            .push(GitHubAutomationEvent::NotificationRecorded(NotificationRecord {
                id: fingerprint(std::slice::from_ref(&dedupe)),
                issue_id: link.issue_id.clone(),
                assignee: assignee.to_owned(),
                repository_id: link.repository_id,
                pull_number: link.pull_number,
                reason,
                dedupe_key: dedupe,
                sent: false,
                created_at_ms: context.now_ms.max(observed_at.timestamp_millis().max(0) as u64),
            }));
    }

    #[allow(clippy::too_many_arguments)]
    fn operation(
        &mut self,
        state: &GitHubAutomationState,
        link: &IssueLink,
        rule: &AutomationRule,
        trigger: AutomationTransition,
        issue: &IssueAutomationFacts,
        target: WorkflowTarget,
        context: &EvaluationContext,
        delivery_id: &str,
        observed_at: DateTime<chrono::Utc>,
        dedupe: String,
    ) {
        let operation_id = fingerprint(std::slice::from_ref(&dedupe));
        if state.operations().contains_key(&operation_id) || !self.operations.insert(operation_id.clone()) {
            return;
        }
        self.events
            .push(GitHubAutomationEvent::TransitionPlanned(TransitionOperation {
                id: operation_id,
                issue_id: link.issue_id.clone(),
                link_key: link.key(),
                repository_id: link.repository_id,
                pull_number: link.pull_number,
                rule_id: rule.id.clone(),
                rule_version: rule.revision,
                trigger,
                expected_issue_revision: issue.revision,
                previous_status: issue.status.clone(),
                previous_step_id: issue.workflow_step_id.as_ref().map(ToString::to_string),
                target,
                state: OperationState::Pending,
                blocked_reason: None,
                resulting_issue_revision: None,
                resulting_step_id: None,
                actor: context.actor.clone(),
                delivery_id: delivery_id.to_owned(),
                observed_at_ms: observed_at.timestamp_millis().max(0) as u64,
                created_at_ms: context.now_ms,
                settled_at_ms: None,
            }));
    }

    fn operation_audit(
        &mut self,
        state: &GitHubAutomationState,
        operation: &TransitionOperation,
        settlement: &Settlement,
        now_ms: u64,
    ) {
        let (outcome, reason, previous, resulting) = match settlement {
            Settlement::Applied {
                previous_step_id,
                resulting_step_id,
                ..
            } => (
                AuditOutcome::Applied,
                None,
                previous_step_id.as_ref(),
                resulting_step_id.as_ref(),
            ),
            Settlement::Skipped { reason } => (AuditOutcome::Skipped, Some(*reason), None, None),
        };
        let dedupe = format!("operation:{}", operation.id);
        if state.has_audit(&dedupe) || !self.audits.insert(dedupe.clone()) {
            return;
        }
        self.events.push(GitHubAutomationEvent::AuditRecorded(AuditEntry {
            sequence: self.next_sequence(state),
            issue_id: operation.issue_id.clone(),
            repository_id: operation.repository_id,
            pull_number: operation.pull_number,
            rule_version: operation.rule_version,
            trigger: operation.trigger,
            outcome,
            reason,
            previous_status: Some(operation.previous_status.clone()),
            resulting_status: (outcome == AuditOutcome::Applied).then(|| operation.target.base_status.clone()),
            step_id: resulting.or(operation.target.step_id.as_ref()).cloned(),
            previous_step_id: previous.or(operation.previous_step_id.as_ref()).cloned(),
            resulting_step_id: resulting.cloned().or_else(|| {
                (outcome == AuditOutcome::Applied)
                    .then(|| operation.target.step_id.clone())
                    .flatten()
            }),
            actor: operation.actor.clone(),
            delivery_id: operation.delivery_id.clone(),
            observed_at_ms: operation.observed_at_ms,
            recorded_at_ms: now_ms,
            dedupe_key: dedupe,
        }));
    }
}

#[allow(clippy::too_many_arguments)]
fn evaluate_link(
    planner: &mut Planner,
    state: &GitHubAutomationState,
    link: &IssueLink,
    trigger: AutomationTransition,
    facts: Option<&PullRequestFacts>,
    context: &EvaluationContext,
) {
    let Some(rule) = state.rule() else {
        planner.audit(
            state,
            link,
            0,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::NoConfirmedLink),
            None,
            None,
            None,
            context,
            "",
            timestamp(context.now_ms),
            &format!("rule-missing:{}", link.key()),
        );
        return;
    };
    let delivery_id = facts.map_or_else(String::new, |facts| facts.order.delivery_id.clone());
    let observed_at = facts.map_or_else(|| timestamp(context.now_ms), |facts| facts.updated_at);
    if !link.confirmed {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::LinkUnconfirmed),
            None,
            None,
            None,
            context,
            &delivery_id,
            observed_at,
            &format!("unconfirmed:{}", link.key()),
        );
        return;
    }
    if !rule.enabled {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::AutomationDisabled),
            None,
            None,
            None,
            context,
            &delivery_id,
            observed_at,
            &format!("disabled:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    if !context.repository_bound
        || context.integration_id != rule.integration_id
        || link.repository_id != rule.repository_id
    {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::RepositoryNotBound),
            None,
            None,
            None,
            context,
            &delivery_id,
            observed_at,
            &format!("repository:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    let Some(issue) = context.issues.get(&link.issue_id) else {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::IssueUnavailable),
            None,
            None,
            None,
            context,
            &delivery_id,
            observed_at,
            &format!("issue-unavailable:{}", link.key()),
        );
        return;
    };
    if !context.maintainer_access.get(&link.key()).copied().unwrap_or(false) {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::PermissionChanged),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &delivery_id,
            observed_at,
            &format!("maintainer-permission:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    let Some(facts) = facts else {
        planner.pending(state, link, &delivery_id, context, observed_at);
        return;
    };
    if facts.base_branch != rule.allowed_base_branch {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::BranchExcluded),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &delivery_id,
            facts.updated_at,
            &format!("branch:{}:{}:{}", rule.revision, link.key(), facts.base_branch),
        );
        return;
    }
    let access = context.access.get(&link.issue_id).cloned().unwrap_or_default();
    let action = effective_action(trigger, facts);
    match action {
        AutomationTransition::Merged => merge_gate(planner, state, link, rule, issue, facts, access, context, trigger),
        AutomationTransition::ClosedUnmerged => {
            closed_unmerged(planner, state, link, rule, issue, facts, access, context, trigger)
        }
        AutomationTransition::Reopened if !issue.is_open() => planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::IssueClosed),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &delivery_id,
            facts.updated_at,
            &format!("reopened-closed:{}:{}", rule.revision, link.key()),
        ),
        AutomationTransition::Reopened if facts.draft => {
            draft_transition(planner, state, link, rule, issue, facts, access, context, trigger)
        }
        AutomationTransition::Reopened => {
            ready_transition(planner, state, link, rule, issue, facts, access, context, trigger)
        }
        AutomationTransition::DraftOpened | AutomationTransition::ConvertedToDraft => {
            draft_transition(planner, state, link, rule, issue, facts, access, context, trigger)
        }
        AutomationTransition::ReadyForReview => {
            ready_transition(planner, state, link, rule, issue, facts, access, context, trigger)
        }
        _ => {}
    }
}

fn effective_action(trigger: AutomationTransition, facts: &PullRequestFacts) -> AutomationTransition {
    match trigger {
        AutomationTransition::Reevaluation
        | AutomationTransition::ReviewSubmitted
        | AutomationTransition::ReviewDismissed => {
            if facts.merged {
                AutomationTransition::Merged
            } else if facts.state == "closed" {
                AutomationTransition::ClosedUnmerged
            } else if facts.draft {
                AutomationTransition::ConvertedToDraft
            } else {
                AutomationTransition::ReadyForReview
            }
        }
        other => other,
    }
}

#[allow(clippy::too_many_arguments)]
fn require_write_access(
    planner: &mut Planner,
    state: &GitHubAutomationState,
    link: &IssueLink,
    rule: &AutomationRule,
    issue: &IssueAutomationFacts,
    access: &AutomationAccess,
    context: &EvaluationContext,
    trigger: AutomationTransition,
    facts: &PullRequestFacts,
) -> bool {
    if access.can_read && access.can_manage {
        return true;
    }
    planner.audit(
        state,
        link,
        rule.revision,
        trigger,
        AuditOutcome::Skipped,
        Some(AutomationReason::PermissionChanged),
        Some(issue.status.clone()),
        None,
        None,
        context,
        &facts.order.delivery_id,
        facts.updated_at,
        &format!("write-permission:{}:{}", rule.revision, link.key()),
    );
    false
}

#[allow(clippy::too_many_arguments)]
fn draft_transition(
    planner: &mut Planner,
    state: &GitHubAutomationState,
    link: &IssueLink,
    rule: &AutomationRule,
    issue: &IssueAutomationFacts,
    facts: &PullRequestFacts,
    access: AutomationAccess,
    context: &EvaluationContext,
    trigger: AutomationTransition,
) {
    if !require_write_access(planner, state, link, rule, issue, &access, context, trigger, facts) {
        return;
    }
    if target_is_current(context, issue, &rule.draft_target) {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::AlreadyInTarget),
            Some(issue.status.clone()),
            Some(IssueStatus::InProgress),
            rule.draft_target.step_id.clone(),
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("draft-current:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    let undo = issue.status == IssueStatus::InReview
        && state.operations().values().any(|operation| {
            operation.link_key == link.key()
                && operation.rule_id == rule.id
                && operation.trigger == AutomationTransition::ReadyForReview
                && operation.state == OperationState::Applied
                && operation.resulting_issue_revision == Some(issue.revision)
        });
    if issue.status == IssueStatus::InReview && !undo {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::NotEligible),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("draft-ineligible:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    if issue.status != IssueStatus::InProgress && issue.status != IssueStatus::InReview {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::NotStarted),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("draft-ineligible:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    plan_transition(
        planner,
        state,
        link,
        rule,
        trigger,
        issue,
        rule.draft_target.clone(),
        context,
        &facts.order.delivery_id,
        facts.updated_at,
        format!("draft:{}:{}:{}", rule.revision, link.key(), facts.last_fingerprint),
    );
}

#[allow(clippy::too_many_arguments)]
fn ready_transition(
    planner: &mut Planner,
    state: &GitHubAutomationState,
    link: &IssueLink,
    rule: &AutomationRule,
    issue: &IssueAutomationFacts,
    facts: &PullRequestFacts,
    access: AutomationAccess,
    context: &EvaluationContext,
    trigger: AutomationTransition,
) {
    if !require_write_access(planner, state, link, rule, issue, &access, context, trigger, facts) {
        return;
    }
    if target_is_current(context, issue, &rule.review_target) {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::AlreadyInTarget),
            Some(issue.status.clone()),
            Some(IssueStatus::InReview),
            rule.review_target.step_id.clone(),
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("ready-current:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    if issue.status != IssueStatus::InProgress && issue.status != IssueStatus::InReview {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::NotStarted),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("ready-not-started:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    plan_transition(
        planner,
        state,
        link,
        rule,
        trigger,
        issue,
        rule.review_target.clone(),
        context,
        &facts.order.delivery_id,
        facts.updated_at,
        format!("ready:{}:{}:{}", rule.revision, link.key(), facts.last_fingerprint),
    );
}

#[allow(clippy::too_many_arguments)]
fn closed_unmerged(
    planner: &mut Planner,
    state: &GitHubAutomationState,
    link: &IssueLink,
    rule: &AutomationRule,
    issue: &IssueAutomationFacts,
    facts: &PullRequestFacts,
    access: AutomationAccess,
    context: &EvaluationContext,
    trigger: AutomationTransition,
) {
    if !issue.is_open() {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::IssueClosed),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("closed-unmerged-closed:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    if !access.can_post {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::PermissionChanged),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("notify-permission:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    if issue.assignees.is_empty() {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::NoAssignee),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("no-assignee:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    for assignee in &issue.assignees {
        planner.notification(
            state,
            link,
            assignee,
            AutomationReason::PullRequestClosedUnmerged,
            context,
            facts.updated_at,
            format!(
                "closed-unmerged:{}:{}:{}",
                rule.revision,
                link.key(),
                facts.last_fingerprint
            ),
        );
    }
    planner.audit(
        state,
        link,
        rule.revision,
        trigger,
        AuditOutcome::Notified,
        Some(AutomationReason::PullRequestClosedUnmerged),
        Some(issue.status.clone()),
        Some(issue.status.clone()),
        None,
        context,
        &facts.order.delivery_id,
        facts.updated_at,
        &format!(
            "closed-unmerged:{}:{}:{}",
            rule.revision,
            link.key(),
            facts.last_fingerprint
        ),
    );
}

#[allow(clippy::too_many_arguments)]
fn merge_gate(
    planner: &mut Planner,
    state: &GitHubAutomationState,
    link: &IssueLink,
    rule: &AutomationRule,
    issue: &IssueAutomationFacts,
    facts: &PullRequestFacts,
    access: AutomationAccess,
    context: &EvaluationContext,
    trigger: AutomationTransition,
) {
    if !facts.merged {
        planner.pending(state, link, &facts.order.delivery_id, context, facts.updated_at);
        return;
    }
    if !issue.is_open() {
        let reason = if link.completion_operation_id.is_some() {
            AutomationReason::AlreadyApplied
        } else {
            AutomationReason::IssueClosed
        };
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(reason),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("merge-closed:{}:{}:{}", rule.revision, link.key(), reason.as_str()),
        );
        return;
    }
    let closing: Vec<_> = state.closing_links_for_issue(&link.issue_id).collect();
    if closing
        .iter()
        .any(|other| other.completion_operation_id.is_some() || other.manual_override)
    {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::ManualOverride),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("manual-override:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    if link.role != IssueLinkRole::Closing || closing.is_empty() {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::NoConfirmedLink),
            Some(issue.status.clone()),
            None,
            None,
            context,
            &facts.order.delivery_id,
            facts.updated_at,
            &format!("no-closing:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    let mut gate = Vec::new();
    for closing_link in closing {
        let key = closing_link.pull_key();
        let closing_facts =
            if closing_link.repository_id == facts.repository_id && closing_link.pull_number == facts.number {
                Some(facts)
            } else {
                state.pull_requests().get(&key)
            };
        let Some(closing_facts) = closing_facts else {
            planner.pending(state, closing_link, &facts.order.delivery_id, context, facts.updated_at);
            return;
        };
        if closing_facts.base_branch != rule.allowed_base_branch {
            planner.audit(
                state,
                closing_link,
                rule.revision,
                trigger,
                AuditOutcome::Skipped,
                Some(AutomationReason::BranchExcluded),
                Some(issue.status.clone()),
                None,
                None,
                context,
                &facts.order.delivery_id,
                closing_facts.updated_at,
                &format!(
                    "merge-branch:{}:{}:{}",
                    rule.revision,
                    closing_link.key(),
                    closing_facts.base_branch
                ),
            );
            return;
        }
        let review = match planner.events.first() {
            Some(GitHubAutomationEvent::ReviewObserved { pull, review }) if pull == &key => Some(review),
            _ => None,
        };
        let approved = state.approvals(&key, &closing_facts.head_sha, review).count() as u32;
        gate.push(format!(
            "{}:{}:{}:{approved}",
            closing_link.key(),
            closing_facts.merged,
            closing_facts.head_sha
        ));
        if !closing_facts.merged {
            planner.audit(
                state,
                closing_link,
                rule.revision,
                trigger,
                AuditOutcome::Skipped,
                Some(AutomationReason::WaitingForClosingPullRequests),
                Some(issue.status.clone()),
                None,
                None,
                context,
                &facts.order.delivery_id,
                closing_facts.updated_at,
                &format!(
                    "merge-waiting:{}:{}:{}:{}",
                    rule.revision,
                    link.key(),
                    closing_link.key(),
                    gate.join("|")
                ),
            );
            return;
        }
        if approved < rule.required_approvals {
            planner.audit(
                state,
                closing_link,
                rule.revision,
                trigger,
                AuditOutcome::Skipped,
                Some(AutomationReason::ApprovalMissing),
                Some(issue.status.clone()),
                None,
                None,
                context,
                &facts.order.delivery_id,
                closing_facts.updated_at,
                &format!(
                    "merge-approval:{}:{}:{}:{approved}:{}",
                    rule.revision,
                    closing_link.key(),
                    closing_facts.head_sha,
                    rule.required_approvals
                ),
            );
            return;
        }
    }
    if !require_write_access(planner, state, link, rule, issue, &access, context, trigger, facts) {
        return;
    }
    plan_transition(
        planner,
        state,
        link,
        rule,
        trigger,
        issue,
        rule.merge_target.clone(),
        context,
        &facts.order.delivery_id,
        facts.updated_at,
        format!(
            "merge:{}:{}:{}:{}",
            rule.revision,
            link.key(),
            facts.last_fingerprint,
            gate.join("|")
        ),
    );
}

fn target_is_current(context: &EvaluationContext, issue: &IssueAutomationFacts, target: &WorkflowTarget) -> bool {
    BoardWorkflowTargetMapper {
        workflow: &context.workflow,
    }
    .resolve(target, &issue.status, issue.workflow_step_id.as_ref())
    .is_ok_and(|resolved| resolved.is_none())
}

#[allow(clippy::too_many_arguments)]
fn plan_transition(
    planner: &mut Planner,
    state: &GitHubAutomationState,
    link: &IssueLink,
    rule: &AutomationRule,
    trigger: AutomationTransition,
    issue: &IssueAutomationFacts,
    target: WorkflowTarget,
    context: &EvaluationContext,
    delivery_id: &str,
    observed_at: DateTime<chrono::Utc>,
    dedupe: String,
) {
    let mapper = BoardWorkflowTargetMapper {
        workflow: &context.workflow,
    };
    let mapped = match mapper.resolve(&target, &issue.status, issue.workflow_step_id.as_ref()) {
        Ok(Some(mapped)) => mapped,
        Ok(None) => {
            planner.audit(
                state,
                link,
                rule.revision,
                trigger,
                AuditOutcome::Skipped,
                Some(AutomationReason::AlreadyInTarget),
                Some(issue.status.clone()),
                Some(issue.status.clone()),
                target.step_id,
                context,
                delivery_id,
                observed_at,
                &format!("target-current:{}:{}", rule.revision, link.key()),
            );
            return;
        }
        Err(_) => {
            planner.audit(
                state,
                link,
                rule.revision,
                trigger,
                AuditOutcome::Skipped,
                Some(AutomationReason::TargetUnavailable),
                Some(issue.status.clone()),
                None,
                target.step_id,
                context,
                delivery_id,
                observed_at,
                &format!("target-unavailable:{}:{}", rule.revision, link.key()),
            );
            return;
        }
    };
    let mapped_status = mapped.status.clone();
    let target = WorkflowTarget {
        base_status: mapped.status,
        step_id: mapped.step_id.map(|id| id.to_string()),
    };
    let operation_id = fingerprint(std::slice::from_ref(&dedupe));
    if let Some(existing) = state.operations().get(&operation_id) {
        if existing.blocked_reason == Some(AutomationReason::PermissionChanged) {
            let retry = format!("{dedupe}:retry:{}", issue.revision);
            let retry_id = fingerprint(std::slice::from_ref(&retry));
            if state.operations().contains_key(&retry_id) {
                return;
            }
            planner.operation(
                state,
                link,
                rule,
                trigger,
                issue,
                target,
                context,
                delivery_id,
                observed_at,
                retry,
            );
            return;
        }
        let reason = match existing.state {
            OperationState::Applied => AutomationReason::AlreadyApplied,
            OperationState::Skipped => existing.blocked_reason.unwrap_or(AutomationReason::AlreadyApplied),
            OperationState::Pending => AutomationReason::PendingVerification,
        };
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(reason),
            Some(issue.status.clone()),
            Some(mapped_status),
            target.step_id,
            context,
            delivery_id,
            observed_at,
            &format!("operation-existing:{operation_id}"),
        );
        return;
    }
    if link.manual_override {
        planner.audit(
            state,
            link,
            rule.revision,
            trigger,
            AuditOutcome::Skipped,
            Some(AutomationReason::ManualOverride),
            Some(issue.status.clone()),
            None,
            None,
            context,
            delivery_id,
            observed_at,
            &format!("manual-override:{}:{}", rule.revision, link.key()),
        );
        return;
    }
    planner.operation(
        state,
        link,
        rule,
        trigger,
        issue,
        target,
        context,
        delivery_id,
        observed_at,
        dedupe,
    );
}

fn timestamp(ms: u64) -> DateTime<chrono::Utc> {
    DateTime::from_timestamp_millis(ms.min(i64::MAX as u64) as i64).unwrap_or_else(chrono::Utc::now)
}
