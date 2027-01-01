use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use trogon_decider::{EventData, EventDecode, EventEncode, EventType, Evolve, Terminal, TerminalCheck};
use trogon_decider_runtime::EventIdentity;

use super::constants::{GITHUB_AUTOMATION_EVENT_TYPE, MAX_AUDIT_ENTRIES, MAX_NOTIFICATIONS};
use super::model::*;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum GitHubAutomationEvent {
    RuleSaved(AutomationRule),
    LinkSaved(IssueLink),
    LinkRevoked {
        key: String,
    },
    PullRequestObserved(PullRequestFacts),
    ReviewObserved {
        pull: String,
        review: ReviewFact,
    },
    VerificationPendingRecorded(PendingVerification),
    VerificationPendingCleared {
        pull: String,
    },
    TransitionPlanned(TransitionOperation),
    TransitionSettled {
        operation_id: String,
        state: OperationState,
        reason: Option<AutomationReason>,
        resulting_issue_revision: Option<u64>,
        #[serde(default)]
        previous_step_id: Option<String>,
        #[serde(default)]
        resulting_step_id: Option<String>,
        settled_at_ms: u64,
    },
    TransitionBlocked {
        operation_id: String,
        reason: AutomationReason,
        blocked_at_ms: u64,
    },
    AuditRecorded(AuditEntry),
    NotificationRecorded(NotificationRecord),
    NotificationSent {
        notification_id: String,
    },
}

impl EventType for GitHubAutomationEvent {
    type Error = std::convert::Infallible;

    fn event_type(&self) -> Result<&'static str, Self::Error> {
        Ok(GITHUB_AUTOMATION_EVENT_TYPE)
    }
}

impl EventIdentity for GitHubAutomationEvent {}

impl EventEncode for GitHubAutomationEvent {
    type Error = serde_json::Error;

    fn encode(&self) -> Result<Vec<u8>, Self::Error> {
        serde_json::to_vec(self)
    }
}

impl EventDecode for GitHubAutomationEvent {
    type Error = serde_json::Error;

    fn decode(event: EventData<'_>) -> Result<Option<Self>, Self::Error> {
        if event.event_type != GITHUB_AUTOMATION_EVENT_TYPE {
            return Ok(None);
        }
        serde_json::from_slice(event.payload).map(Some)
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize)]
pub struct GitHubAutomationState {
    rule: Option<AutomationRule>,
    links: BTreeMap<String, IssueLink>,
    pull_requests: BTreeMap<String, PullRequestFacts>,
    reviews: BTreeMap<String, BTreeMap<String, ReviewFact>>,
    pending_verifications: BTreeMap<String, PendingVerification>,
    operations: BTreeMap<String, TransitionOperation>,
    audits: Vec<AuditEntry>,
    audit_keys: BTreeSet<String>,
    notifications: BTreeMap<String, NotificationRecord>,
    sequence: u64,
}

impl GitHubAutomationState {
    pub fn rule(&self) -> Option<&AutomationRule> {
        self.rule.as_ref()
    }

    pub fn into_rule(self) -> Option<AutomationRule> {
        self.rule
    }

    pub fn links(&self) -> &BTreeMap<String, IssueLink> {
        &self.links
    }

    pub fn pull_requests(&self) -> &BTreeMap<String, PullRequestFacts> {
        &self.pull_requests
    }

    pub fn pending_verifications(&self) -> &BTreeMap<String, PendingVerification> {
        &self.pending_verifications
    }

    pub fn operations(&self) -> &BTreeMap<String, TransitionOperation> {
        &self.operations
    }

    pub fn audits(&self) -> &[AuditEntry] {
        &self.audits
    }

    pub fn notifications(&self) -> &BTreeMap<String, NotificationRecord> {
        &self.notifications
    }

    pub(super) fn review(&self, pull: &str, reviewer: &str) -> Option<&ReviewFact> {
        self.reviews.get(pull)?.get(reviewer)
    }

    pub(super) fn has_audit(&self, key: &str) -> bool {
        self.audit_keys.contains(key)
    }

    pub(super) fn sequence(&self) -> u64 {
        self.sequence
    }

    pub fn links_for_pull(&self, pull: &str) -> impl Iterator<Item = &IssueLink> {
        self.links.values().filter(move |link| link.pull_key() == pull)
    }

    pub fn links_for_issue(&self, issue_id: &str) -> impl Iterator<Item = &IssueLink> {
        self.links.values().filter(move |link| link.issue_id == issue_id)
    }

    pub fn closing_links_for_issue(&self, issue_id: &str) -> impl Iterator<Item = &IssueLink> {
        self.links_for_issue(issue_id)
            .filter(|link| link.confirmed && link.role == IssueLinkRole::Closing)
    }

    pub fn approved_reviewers(&self, pull: &str, head_sha: &str) -> BTreeSet<String> {
        self.approvals(pull, head_sha, None)
            .map(|review| review.reviewer.clone())
            .collect()
    }

    pub(super) fn approvals<'a>(
        &'a self,
        pull: &str,
        head_sha: &'a str,
        incoming: Option<&'a ReviewFact>,
    ) -> impl Iterator<Item = &'a ReviewFact> {
        let incoming = incoming.filter(|review| self.should_record_review(pull, review));
        self.reviews
            .get(pull)
            .into_iter()
            .flat_map(|reviews| reviews.values())
            .filter(move |review| incoming.is_none_or(|new| new.reviewer != review.reviewer))
            .chain(incoming)
            .filter(move |review| {
                !review.bot && review.state == ReviewState::Approved && review.commit_id.as_deref() == Some(head_sha)
            })
    }

    fn should_record_review(&self, pull: &str, review: &ReviewFact) -> bool {
        self.review(pull, &review.reviewer)
            .is_none_or(|current| review.submitted_at >= current.submitted_at)
    }
}

impl Evolve<GitHubAutomationEvent> for GitHubAutomationState {
    type Error = GitHubAutomationError;

    fn evolve(self, event: &GitHubAutomationEvent) -> Result<Self, Self::Error> {
        let mut next = self;
        next.sequence = next
            .sequence
            .checked_add(1)
            .ok_or(GitHubAutomationError::Invalid("automation sequence"))?;
        match event {
            GitHubAutomationEvent::RuleSaved(rule) => {
                rule.validate()?;
                next.rule = Some(rule.clone());
            }
            GitHubAutomationEvent::LinkSaved(link) => {
                next.links.insert(link.key(), link.clone());
            }
            GitHubAutomationEvent::LinkRevoked { key } => {
                next.links.remove(key);
            }
            GitHubAutomationEvent::PullRequestObserved(facts) => {
                if next
                    .pull_requests
                    .get(&facts.key())
                    .is_none_or(|current| facts.order > current.order)
                {
                    next.pull_requests.insert(facts.key(), facts.clone());
                }
            }
            GitHubAutomationEvent::ReviewObserved { pull, review } => {
                if next.should_record_review(pull, review) {
                    next.reviews
                        .entry(pull.clone())
                        .or_default()
                        .insert(review.reviewer.clone(), review.clone());
                }
            }
            GitHubAutomationEvent::VerificationPendingRecorded(pending) => {
                next.pending_verifications.insert(pending.key(), pending.clone());
            }
            GitHubAutomationEvent::VerificationPendingCleared { pull } => {
                next.pending_verifications.remove(pull);
            }
            GitHubAutomationEvent::TransitionPlanned(operation) => {
                next.operations.insert(operation.id.clone(), operation.clone());
            }
            GitHubAutomationEvent::TransitionSettled {
                operation_id,
                state,
                reason,
                resulting_issue_revision,
                previous_step_id,
                resulting_step_id,
                settled_at_ms,
            } => {
                let operation = next
                    .operations
                    .get_mut(operation_id)
                    .ok_or(GitHubAutomationError::OperationMissing)?;
                operation.state = *state;
                operation.blocked_reason = *reason;
                operation.resulting_issue_revision = *resulting_issue_revision;
                if previous_step_id.is_some() {
                    operation.previous_step_id = previous_step_id.clone();
                }
                operation.resulting_step_id = resulting_step_id.clone();
                operation.settled_at_ms = Some(*settled_at_ms);
                if let Some(link) = next.links.get_mut(&operation.link_key) {
                    if *state == OperationState::Applied
                        && operation.target.base_status == crate::issue::IssueStatus::Done
                    {
                        link.completion_operation_id = Some(operation.id.clone());
                    }
                    if *state == OperationState::Skipped && *reason == Some(AutomationReason::ManualOverride) {
                        link.manual_override = true;
                    }
                }
            }
            GitHubAutomationEvent::TransitionBlocked {
                operation_id,
                reason,
                blocked_at_ms: _,
            } => {
                let operation = next
                    .operations
                    .get_mut(operation_id)
                    .ok_or(GitHubAutomationError::OperationMissing)?;
                if operation.state == OperationState::Pending {
                    operation.state = OperationState::Skipped;
                    operation.blocked_reason = Some(*reason);
                }
            }
            GitHubAutomationEvent::AuditRecorded(audit) => {
                if next.audit_keys.insert(audit.dedupe_key.clone()) {
                    next.audits.push(audit.clone());
                    if next.audits.len() > MAX_AUDIT_ENTRIES {
                        let overflow = next.audits.len() - MAX_AUDIT_ENTRIES;
                        next.audits.drain(0..overflow);
                    }
                }
            }
            GitHubAutomationEvent::NotificationRecorded(notification) => {
                if !next
                    .notifications
                    .values()
                    .any(|existing| existing.dedupe_key == notification.dedupe_key)
                {
                    next.notifications.insert(notification.id.clone(), notification.clone());
                    if next.notifications.len() > MAX_NOTIFICATIONS {
                        let oldest = next
                            .notifications
                            .values()
                            .min_by_key(|item| item.created_at_ms)
                            .map(|item| item.id.clone());
                        if let Some(oldest) = oldest {
                            next.notifications.remove(&oldest);
                        }
                    }
                }
            }
            GitHubAutomationEvent::NotificationSent { notification_id } => {
                let notification = next
                    .notifications
                    .get_mut(notification_id)
                    .ok_or(GitHubAutomationError::NotificationMissing)?;
                notification.sent = true;
            }
        }
        Ok(next)
    }
}

impl Terminal for GitHubAutomationState {
    type Outcome = std::convert::Infallible;

    fn terminal_outcome(_: TerminalCheck<Self>) -> Option<Self::Outcome> {
        None
    }
}
