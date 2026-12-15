use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::board::{AccessContext, Permissions, Principal};
use crate::issue::IssueStatus;
use crate::workflow::Workflow;
use crate::workflow_step::{WorkflowBaseStatus, WorkflowStepId};

pub const GITHUB_AUTOMATION_RULE_ID: &str = "github-default";
pub const MAX_REQUIRED_APPROVALS: u32 = 32;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RepositoryId(NonZeroU64);

impl RepositoryId {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PullRequestNumber(NonZeroU64);

impl PullRequestNumber {
    pub fn new(value: u64) -> Option<Self> {
        NonZeroU64::new(value).map(Self)
    }

    pub const fn get(self) -> u64 {
        self.0.get()
    }
}

pub fn pull_key(repository_id: RepositoryId, number: PullRequestNumber) -> String {
    format!("{}:{}", repository_id.get(), number.get())
}

pub fn link_key(repository_id: RepositoryId, number: PullRequestNumber, issue_id: &str) -> String {
    format!("{}:{}:{issue_id}", repository_id.get(), number.get())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IssueLinkRole {
    Closing,
    Informational,
}

impl IssueLinkRole {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Closing => "closing",
            Self::Informational => "informational",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "closing" => Some(Self::Closing),
            "informational" => Some(Self::Informational),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct MaintainerAuthority {
    pub principal: Principal,
    pub groups: BTreeSet<String>,
    pub role_cap: Permissions,
    pub actor: String,
}

impl MaintainerAuthority {
    pub fn capture(access: &AccessContext, actor: String) -> Self {
        Self {
            principal: access.principal.clone(),
            groups: access.groups.clone(),
            role_cap: access.role_cap.clone(),
            actor,
        }
    }

    pub fn access_context(&self) -> AccessContext {
        AccessContext {
            principal: self.principal.clone(),
            github: None,
            groups: self.groups.clone(),
            role_cap: self.role_cap.clone(),
            delegated_cap: None,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct IssueLink {
    pub issue_id: String,
    pub repository_id: RepositoryId,
    pub pull_number: PullRequestNumber,
    pub role: IssueLinkRole,
    pub confirmed: bool,
    pub confirmed_by: MaintainerAuthority,
    pub confirmed_at_ms: u64,
    pub rule_version: u64,
    pub revision: u64,
    /// Set when a guarded write lost to a person's concurrent status change.
    pub manual_override: bool,
    /// Set once this closing link has completed the issue.
    pub completion_operation_id: Option<String>,
}

impl IssueLink {
    pub fn key(&self) -> String {
        link_key(self.repository_id, self.pull_number, &self.issue_id)
    }

    pub fn pull_key(&self) -> String {
        pull_key(self.repository_id, self.pull_number)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct WorkflowTarget {
    pub base_status: IssueStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub step_id: Option<String>,
}

impl WorkflowTarget {
    pub fn new(base_status: IssueStatus, step_id: Option<String>) -> Self {
        Self { base_status, step_id }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AutomationRule {
    pub id: String,
    pub enabled: bool,
    pub integration_id: String,
    pub repository_id: RepositoryId,
    pub allowed_base_branch: String,
    pub required_approvals: u32,
    pub draft_target: WorkflowTarget,
    pub review_target: WorkflowTarget,
    pub merge_target: WorkflowTarget,
    pub revision: u64,
}

impl AutomationRule {
    pub fn validate(&self) -> Result<(), GitHubAutomationError> {
        if self.id != GITHUB_AUTOMATION_RULE_ID
            || self.integration_id.trim().is_empty()
            || self.integration_id.len() > 128
            || self.allowed_base_branch.trim().is_empty()
            || self.allowed_base_branch.len() > 256
            || self.required_approvals > MAX_REQUIRED_APPROVALS
        {
            return Err(GitHubAutomationError::Invalid("automation rule"));
        }
        for (target, expected) in [
            (&self.draft_target, IssueStatus::InProgress),
            (&self.review_target, IssueStatus::InReview),
            (&self.merge_target, IssueStatus::Done),
        ] {
            if target.base_status != expected
                || target
                    .step_id
                    .as_ref()
                    .is_some_and(|step| WorkflowStepId::parse(step).is_err())
            {
                return Err(GitHubAutomationError::Invalid("workflow target"));
            }
        }
        Ok(())
    }

    pub fn target(&self, transition: AutomationTransition) -> &WorkflowTarget {
        match transition {
            AutomationTransition::DraftOpened | AutomationTransition::ConvertedToDraft => &self.draft_target,
            AutomationTransition::ReadyForReview | AutomationTransition::Reopened => &self.review_target,
            AutomationTransition::Merged => &self.merge_target,
            _ => &self.draft_target,
        }
    }

    pub fn target_references(&self) -> Vec<RuleTargetReference> {
        [
            ("draft", &self.draft_target),
            ("ready_for_review", &self.review_target),
            ("merged", &self.merge_target),
        ]
        .into_iter()
        .map(|(transition, target)| RuleTargetReference {
            rule_id: self.id.clone(),
            transition: transition.to_owned(),
            base_status: target.base_status.clone(),
            step_id: target.step_id.clone(),
        })
        .collect()
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ResolvedWorkflowTarget {
    pub status: IssueStatus,
    pub step_id: Option<WorkflowStepId>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WorkflowTargetResolutionError {
    Invalid,
    Unavailable,
}

/// Resolves a configured automation target against the board's current
/// workflow. A base-only target keeps the legacy default-status behavior.
pub trait WorkflowTargetMapper {
    fn resolve(
        &self,
        target: &WorkflowTarget,
        current_status: &IssueStatus,
        current_step_id: Option<&WorkflowStepId>,
    ) -> Result<Option<ResolvedWorkflowTarget>, WorkflowTargetResolutionError>;

    fn issue_status(&self, target: &WorkflowTarget, current: &IssueStatus) -> Option<IssueStatus> {
        self.resolve(target, current, None)
            .ok()
            .flatten()
            .map(|resolved| resolved.status)
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct BaseStatusTargetMapper;

impl WorkflowTargetMapper for BaseStatusTargetMapper {
    fn resolve(
        &self,
        target: &WorkflowTarget,
        current_status: &IssueStatus,
        current_step_id: Option<&WorkflowStepId>,
    ) -> Result<Option<ResolvedWorkflowTarget>, WorkflowTargetResolutionError> {
        Ok((current_status != &target.base_status).then(|| ResolvedWorkflowTarget {
            status: target.base_status.clone(),
            step_id: current_step_id.cloned(),
        }))
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BoardWorkflowTargetMapper<'a> {
    pub workflow: &'a Workflow,
}

impl WorkflowTargetMapper for BoardWorkflowTargetMapper<'_> {
    fn resolve(
        &self,
        target: &WorkflowTarget,
        current_status: &IssueStatus,
        current_step_id: Option<&WorkflowStepId>,
    ) -> Result<Option<ResolvedWorkflowTarget>, WorkflowTargetResolutionError> {
        let base = WorkflowBaseStatus::from_issue_status(&target.base_status);
        let step_id = match &target.step_id {
            Some(raw) => {
                let id = WorkflowStepId::parse(raw).map_err(|_| WorkflowTargetResolutionError::Invalid)?;
                let resolved = self
                    .workflow
                    .canonical_step_id(&id)
                    .ok_or(WorkflowTargetResolutionError::Unavailable)?;
                Some(
                    self.workflow
                        .resolve_explicit(&resolved, Some(base))
                        .map_err(|_| WorkflowTargetResolutionError::Unavailable)?
                        .id
                        .clone(),
                )
            }
            None => {
                if current_status == &target.base_status {
                    return Ok(None);
                }
                Some(
                    self.workflow
                        .resolve_status(base, current_step_id)
                        .map_err(|_| WorkflowTargetResolutionError::Unavailable)?,
                )
            }
        };
        if current_status == &target.base_status && step_id.as_ref() == current_step_id {
            return Ok(None);
        }
        Ok(Some(ResolvedWorkflowTarget {
            status: target.base_status.clone(),
            step_id,
        }))
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct RuleTargetReference {
    pub rule_id: String,
    pub transition: String,
    pub base_status: IssueStatus,
    pub step_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationTransition {
    DraftOpened,
    ConvertedToDraft,
    ReadyForReview,
    ClosedUnmerged,
    Reopened,
    Merged,
    Synchronize,
    Updated,
    ReviewSubmitted,
    ReviewDismissed,
    Reevaluation,
}

impl AutomationTransition {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DraftOpened => "draft_opened",
            Self::ConvertedToDraft => "converted_to_draft",
            Self::ReadyForReview => "ready_for_review",
            Self::ClosedUnmerged => "closed_unmerged",
            Self::Reopened => "reopened",
            Self::Merged => "merged",
            Self::Synchronize => "synchronize",
            Self::Updated => "updated",
            Self::ReviewSubmitted => "review_submitted",
            Self::ReviewDismissed => "review_dismissed",
            Self::Reevaluation => "reevaluation",
        }
    }

    const fn order_rank(self) -> u8 {
        match self {
            Self::Merged => 100,
            Self::Reopened => 90,
            Self::ClosedUnmerged => 80,
            Self::ReadyForReview => 70,
            Self::DraftOpened | Self::ConvertedToDraft => 60,
            Self::Synchronize | Self::Updated => 40,
            Self::ReviewSubmitted | Self::ReviewDismissed | Self::Reevaluation => 0,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PullRequestObservation {
    pub repository_id: RepositoryId,
    pub number: PullRequestNumber,
    pub state: String,
    pub draft: bool,
    pub merged: bool,
    pub base_branch: String,
    pub head_sha: String,
    pub merge_commit_sha: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub trigger: AutomationTransition,
    pub delivery_id: String,
}

impl PullRequestObservation {
    pub fn key(&self) -> String {
        pull_key(self.repository_id, self.number)
    }

    pub fn fingerprint(&self) -> String {
        fingerprint(&[
            self.repository_id.get().to_string(),
            self.number.get().to_string(),
            self.state.clone(),
            self.draft.to_string(),
            self.merged.to_string(),
            self.base_branch.clone(),
            self.head_sha.clone(),
            self.merge_commit_sha.clone().unwrap_or_default(),
            self.updated_at.to_rfc3339(),
            self.trigger.as_str().to_owned(),
        ])
    }

    pub fn order(&self) -> ObservationOrder {
        ObservationOrder {
            updated_at_ms: self.updated_at.timestamp_millis(),
            rank: self.trigger.order_rank(),
            delivery_id: self.delivery_id.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct ObservationOrder {
    pub updated_at_ms: i64,
    pub rank: u8,
    pub delivery_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PullRequestFacts {
    pub repository_id: RepositoryId,
    pub number: PullRequestNumber,
    pub state: String,
    pub draft: bool,
    pub merged: bool,
    pub base_branch: String,
    pub head_sha: String,
    pub merge_commit_sha: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub last_trigger: AutomationTransition,
    pub last_fingerprint: String,
    pub order: ObservationOrder,
}

impl PullRequestFacts {
    pub fn key(&self) -> String {
        pull_key(self.repository_id, self.number)
    }

    pub fn accepts(&self, observation: &PullRequestObservation) -> bool {
        observation.order() > self.order
    }
}

impl From<&PullRequestObservation> for PullRequestFacts {
    fn from(value: &PullRequestObservation) -> Self {
        Self {
            repository_id: value.repository_id,
            number: value.number,
            state: value.state.clone(),
            draft: value.draft,
            merged: value.merged,
            base_branch: value.base_branch.clone(),
            head_sha: value.head_sha.clone(),
            merge_commit_sha: value.merge_commit_sha.clone(),
            updated_at: value.updated_at,
            last_trigger: value.trigger,
            last_fingerprint: value.fingerprint(),
            order: value.order(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewState {
    Approved,
    ChangesRequested,
    Commented,
    Dismissed,
    Unknown,
}

impl ReviewState {
    pub fn parse(value: &str) -> Self {
        match value.to_ascii_lowercase().as_str() {
            "approved" => Self::Approved,
            "changes_requested" => Self::ChangesRequested,
            "commented" => Self::Commented,
            "dismissed" => Self::Dismissed,
            _ => Self::Unknown,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReviewObservation {
    pub repository_id: RepositoryId,
    pub number: PullRequestNumber,
    pub review_id: u64,
    pub reviewer: String,
    pub bot: bool,
    pub state: ReviewState,
    pub commit_id: Option<String>,
    pub submitted_at: DateTime<Utc>,
    pub delivery_id: String,
}

impl ReviewObservation {
    pub fn key(&self) -> String {
        pull_key(self.repository_id, self.number)
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct ReviewFact {
    pub review_id: u64,
    pub reviewer: String,
    pub bot: bool,
    pub state: ReviewState,
    pub commit_id: Option<String>,
    pub submitted_at: DateTime<Utc>,
    pub delivery_id: String,
}

impl From<&ReviewObservation> for ReviewFact {
    fn from(value: &ReviewObservation) -> Self {
        Self {
            review_id: value.review_id,
            reviewer: value.reviewer.clone(),
            bot: value.bot,
            state: value.state,
            commit_id: value.commit_id.clone(),
            submitted_at: value.submitted_at,
            delivery_id: value.delivery_id.clone(),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct PendingVerification {
    pub repository_id: RepositoryId,
    pub number: PullRequestNumber,
    pub reason: String,
    pub delivery_id: String,
    pub observed_at_ms: u64,
}

impl PendingVerification {
    pub fn key(&self) -> String {
        pull_key(self.repository_id, self.number)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditOutcome {
    Applied,
    Skipped,
    PendingVerification,
    Notified,
}

impl AuditOutcome {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::Skipped => "skipped",
            Self::PendingVerification => "pending_verification",
            Self::Notified => "notified",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutomationReason {
    AutomationDisabled,
    LinkUnconfirmed,
    RepositoryNotBound,
    BranchExcluded,
    ApprovalMissing,
    PermissionChanged,
    PendingVerification,
    NoConfirmedLink,
    ManualOverride,
    AlreadyApplied,
    AlreadyInTarget,
    TargetUnavailable,
    NotStarted,
    NotEligible,
    WaitingForClosingPullRequests,
    IssueClosed,
    IssueUnavailable,
    NoAssignee,
    StaleObservation,
    VerificationPending,
    PullRequestClosedUnmerged,
}

impl AutomationReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::AutomationDisabled => "automation_disabled",
            Self::LinkUnconfirmed => "link_unconfirmed",
            Self::RepositoryNotBound => "repository_not_bound",
            Self::BranchExcluded => "branch_excluded",
            Self::ApprovalMissing => "approval_missing",
            Self::PermissionChanged => "permission_changed",
            Self::PendingVerification => "pending_verification",
            Self::NoConfirmedLink => "no_confirmed_link",
            Self::ManualOverride => "manual_override",
            Self::AlreadyApplied => "already_applied",
            Self::AlreadyInTarget => "already_in_target",
            Self::TargetUnavailable => "target_unavailable",
            Self::NotStarted => "not_started",
            Self::NotEligible => "not_eligible",
            Self::WaitingForClosingPullRequests => "waiting_for_closing_pull_requests",
            Self::IssueClosed => "issue_closed",
            Self::IssueUnavailable => "issue_unavailable",
            Self::NoAssignee => "no_assignee",
            Self::StaleObservation => "stale_observation",
            Self::VerificationPending => "verification_pending",
            Self::PullRequestClosedUnmerged => "pull_request_closed_unmerged",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct AuditEntry {
    pub sequence: u64,
    pub issue_id: String,
    pub repository_id: RepositoryId,
    pub pull_number: PullRequestNumber,
    pub rule_version: u64,
    pub trigger: AutomationTransition,
    pub outcome: AuditOutcome,
    pub reason: Option<AutomationReason>,
    pub previous_status: Option<IssueStatus>,
    pub resulting_status: Option<IssueStatus>,
    pub step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_step_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resulting_step_id: Option<String>,
    pub actor: String,
    pub delivery_id: String,
    pub observed_at_ms: u64,
    pub recorded_at_ms: u64,
    pub dedupe_key: String,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationState {
    Pending,
    Applied,
    Skipped,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct TransitionOperation {
    pub id: String,
    pub issue_id: String,
    pub link_key: String,
    pub repository_id: RepositoryId,
    pub pull_number: PullRequestNumber,
    pub rule_id: String,
    pub rule_version: u64,
    pub trigger: AutomationTransition,
    pub expected_issue_revision: u64,
    pub previous_status: IssueStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_step_id: Option<String>,
    pub target: WorkflowTarget,
    pub state: OperationState,
    pub blocked_reason: Option<AutomationReason>,
    pub resulting_issue_revision: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resulting_step_id: Option<String>,
    pub actor: String,
    pub delivery_id: String,
    pub observed_at_ms: u64,
    pub created_at_ms: u64,
    pub settled_at_ms: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct NotificationRecord {
    pub id: String,
    pub issue_id: String,
    pub assignee: String,
    pub repository_id: RepositoryId,
    pub pull_number: PullRequestNumber,
    pub reason: AutomationReason,
    pub dedupe_key: String,
    pub sent: bool,
    pub created_at_ms: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct AutomationAccess {
    pub can_read: bool,
    pub can_post: bool,
    pub can_manage: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IssueAutomationFacts {
    pub issue_id: String,
    pub revision: u64,
    pub status: IssueStatus,
    pub workflow_step_id: Option<WorkflowStepId>,
    pub assignees: BTreeSet<String>,
    pub channel: String,
}

impl IssueAutomationFacts {
    pub fn is_open(&self) -> bool {
        self.status.state_reason().is_none()
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct EvaluationContext {
    pub issues: BTreeMap<String, IssueAutomationFacts>,
    pub access: BTreeMap<String, AutomationAccess>,
    pub maintainer_access: BTreeMap<String, bool>,
    pub workflow: Workflow,
    pub actor: String,
    pub integration_id: String,
    pub repository_bound: bool,
    pub now_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveRule {
    pub expected_revision: u64,
    pub rule: AutomationRule,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SaveLink {
    pub expected_revision: u64,
    pub issue_id: String,
    pub repository_id: RepositoryId,
    pub pull_number: PullRequestNumber,
    pub role: IssueLinkRole,
    pub confirmed: bool,
    pub authority: MaintainerAuthority,
    pub now_ms: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RevokeLink {
    pub issue_id: String,
    pub repository_id: RepositoryId,
    pub pull_number: PullRequestNumber,
    pub expected_revision: u64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AutomationIntent {
    SaveRule(SaveRule),
    SaveLink(SaveLink),
    RevokeLink(RevokeLink),
    ObservePullRequest {
        observation: PullRequestObservation,
        context: EvaluationContext,
    },
    ObserveReview {
        review: ReviewObservation,
        context: EvaluationContext,
    },
    MarkVerificationPending {
        pending: PendingVerification,
        context: EvaluationContext,
    },
    Reevaluate {
        issue_id: Option<String>,
        context: EvaluationContext,
    },
    SettleTransition {
        operation_id: String,
        outcome: Settlement,
        actor: String,
        now_ms: u64,
    },
    BlockTransition {
        operation_id: String,
        reason: AutomationReason,
        actor: String,
        now_ms: u64,
    },
    MarkNotificationSent {
        notification_id: String,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Settlement {
    Applied {
        issue_revision: u64,
        previous_step_id: Option<String>,
        resulting_step_id: Option<String>,
    },
    Skipped {
        reason: AutomationReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GitHubAutomationError {
    #[error("automation rule revision changed")]
    RuleConflict,
    #[error("automation link revision changed")]
    LinkConflict,
    #[error("automation rule is not configured")]
    RuleMissing,
    #[error("automation link does not exist")]
    LinkMissing,
    #[error("automation operation does not exist")]
    OperationMissing,
    #[error("notification does not exist")]
    NotificationMissing,
    #[error("automation input already applied")]
    AlreadyApplied,
    #[error("invalid {0}")]
    Invalid(&'static str),
}

pub fn fingerprint(parts: &[String]) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_be_bytes());
        hasher.update(part.as_bytes());
    }
    hex::encode(hasher.finalize())
}
