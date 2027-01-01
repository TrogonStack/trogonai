//! The approvals a communication record holds, and how one gets answered.
//!
//! An approval is the durable projection of one prepared permission request: the
//! executable payload never lands here, only its digest and the bounded text a
//! person is shown. What a record stores is therefore safe to hand to a parent
//! turn, which is the whole reason the projection exists.

use std::num::NonZeroU64;

use trogonai_harness_contracts::{FileApprovalScope, PermissionMode, RuleDecision};
use trogonai_harness_permissions::{
    CallTarget, FileApprovalRequest, PermissionRequest, PermissionRuleSet, PromptAnswer, SessionGrant, SessionGrants,
    TargetKind, rule_decision_for,
};
use trogonai_harness_types::hash::ContentHasher;
use trogonai_harness_types::{SessionId, ToolName, UnixMillis};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::command::RelationshipAction;
use crate::limits::MAX_ADMISSION_ITEMS;
use crate::name::OperationId;
use crate::queue::{QueueStatus, QueuedMessage};
use crate::validation::within_bounded_text;

use super::fingerprint::{
    IdentityFingerprint, PreparedFingerprint, hash_normalized_grants, hash_optional_string, hash_string,
};
use super::ledger::MutationError;
use super::text::{ApprovalProjection, DeliveryContent};
use super::{MAX_APPROVAL_PROJECTION_BYTES, MAX_DELIVERY_CONTENT_BYTES};

mod constants;

use constants::TERMINAL_TOOL;
use trogonai_harness_tooling::RUN_COMMAND_TOOL;

/// What an approval is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalKind {
    /// A tool call that needs permission.
    Tool,
    /// A change to who a child's parent is.
    Relationship,
}

impl ApprovalKind {
    /// The spelling this kind is written and hashed under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tool => "tool",
            Self::Relationship => "relationship",
        }
    }
}

/// Where an approval has got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalStatus {
    /// Nobody has answered yet.
    Pending,
    /// Allowed, for this call only.
    AllowedOnce,
    /// Allowed, and remembered for the rest of the session.
    AllowedAlways,
    /// Refused.
    Denied,
    /// Somebody stopped the work it belonged to.
    Cancelled,
    /// The work it belonged to ended before anybody answered.
    Stale,
    /// Already spent on the call it authorized.
    Consumed,
}

impl ApprovalStatus {
    /// The spelling this status is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::AllowedOnce => "allowed_once",
            Self::AllowedAlways => "allowed_always",
            Self::Denied => "denied",
            Self::Cancelled => "cancelled",
            Self::Stale => "stale",
            Self::Consumed => "consumed",
        }
    }
}

/// Where an approval that has been answered has got to.
///
/// The six statuses that are not [`ApprovalStatus::Pending`], so that a
/// resolution cannot be recorded as "resolved, pending".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ResolvedStatus {
    /// Allowed, for this call only.
    AllowedOnce,
    /// Allowed, and remembered for the rest of the session.
    AllowedAlways,
    /// Refused.
    Denied,
    /// Somebody stopped the work it belonged to.
    Cancelled,
    /// The work it belonged to ended before anybody answered.
    Stale,
    /// Already spent on the call it authorized.
    Consumed,
}

impl ResolvedStatus {
    /// The status this reads as.
    #[must_use]
    pub const fn status(self) -> ApprovalStatus {
        match self {
            Self::AllowedOnce => ApprovalStatus::AllowedOnce,
            Self::AllowedAlways => ApprovalStatus::AllowedAlways,
            Self::Denied => ApprovalStatus::Denied,
            Self::Cancelled => ApprovalStatus::Cancelled,
            Self::Stale => ApprovalStatus::Stale,
            Self::Consumed => ApprovalStatus::Consumed,
        }
    }
}

/// Whether an approval has been answered, and what the answer was.
///
/// Here they are one value, so a status cannot disagree with the evidence for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ApprovalResolution {
    /// Nobody has answered yet.
    #[default]
    Pending,
    /// Somebody answered.
    Resolved {
        /// What the answer was.
        status: ResolvedStatus,
        /// When it was given.
        at: UnixMillis,
        /// The record generation the answer was written at.
        revision: NonZeroU64,
    },
}

impl ApprovalResolution {
    /// The status this reads as.
    #[must_use]
    pub const fn status(self) -> ApprovalStatus {
        match self {
            Self::Pending => ApprovalStatus::Pending,
            Self::Resolved { status, .. } => status.status(),
        }
    }

    /// Whether nobody has answered yet.
    #[must_use]
    pub const fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }

    /// The generation the answer was written at, when there is one.
    #[must_use]
    pub const fn revision(self) -> Option<NonZeroU64> {
        match self {
            Self::Pending => None,
            Self::Resolved { revision, .. } => Some(revision),
        }
    }

    /// When the answer was given, if it has been.
    #[must_use]
    pub const fn at(self) -> Option<UnixMillis> {
        match self {
            Self::Pending => None,
            Self::Resolved { at, .. } => Some(at),
        }
    }
}

/// A proposed change to who a child's parent is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationshipApproval {
    action: RelationshipAction,
    prospective_parent_id: SessionId,
    operation_id: OperationId,
}

impl RelationshipApproval {
    /// Proposes a change, refusing one nobody can approve.
    ///
    /// [`None`] for [`RelationshipAction::Detach`], which names no prospective
    /// parent and so cannot be what this record holds.
    #[must_use]
    pub fn new(
        action: RelationshipAction,
        prospective_parent_id: SessionId,
        operation_id: OperationId,
    ) -> Option<Self> {
        if action == RelationshipAction::Detach {
            return None;
        }
        Some(Self {
            action,
            prospective_parent_id,
            operation_id,
        })
    }

    /// What is being proposed.
    #[must_use]
    pub const fn action(&self) -> RelationshipAction {
        self.action
    }

    /// The session that would become the parent.
    #[must_use]
    pub const fn prospective_parent_id(&self) -> &SessionId {
        &self.prospective_parent_id
    }

    /// The operation proposing it.
    #[must_use]
    pub const fn operation_id(&self) -> &OperationId {
        &self.operation_id
    }
}

/// The grants an approval would hand out if it were answered with "always".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AdmissionGrants {
    grants: Vec<SessionGrant>,
    requires_review: bool,
}

impl AdmissionGrants {
    /// The most grants one approval may carry.
    pub const MAX_ITEMS: usize = MAX_ADMISSION_ITEMS;

    /// Reads a list of grants as grants this record will hold.
    ///
    /// # Errors
    ///
    /// [`MutationError::InvalidApproval`] when there are too many, or when one
    /// names a permission or a pattern this boundary will not carry.
    pub fn new(grants: Vec<SessionGrant>) -> Result<Self, MutationError> {
        if grants.len() > Self::MAX_ITEMS {
            return Err(MutationError::InvalidApproval);
        }
        for grant in &grants {
            if !within_bounded_text(grant.permission.as_str(), MAX_DELIVERY_CONTENT_BYTES)
                || !within_bounded_text(grant.pattern.as_str(), MAX_APPROVAL_PROJECTION_BYTES)
            {
                return Err(MutationError::InvalidApproval);
            }
        }
        Ok(Self {
            grants,
            requires_review: false,
        })
    }

    /// No grants at all.
    #[must_use]
    pub const fn empty() -> Self {
        Self {
            grants: Vec::new(),
            requires_review: false,
        }
    }

    pub(crate) const fn with_review(mut self, required: bool) -> Self {
        self.requires_review = required;
        self
    }

    /// Whether only the waiting host can authorize a persistent grant.
    #[must_use]
    pub const fn requires_review(&self) -> bool {
        self.requires_review
    }

    /// The grants, in the order they were given.
    #[must_use]
    pub fn as_slice(&self) -> &[SessionGrant] {
        &self.grants
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.grants.is_empty()
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.grants.len()
    }
}

/// What an approval is asking about.
///
/// Here the kind carries what belongs to it, so the other combinations cannot be written down.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApprovalSubject {
    /// A tool call one queued turn is blocked on.
    Tool {
        /// The turn that is blocked.
        work_id: OperationId,
        /// The command, as a person would be shown it.
        command: Option<ApprovalProjection>,
        /// What the repository's git config would make the command run, as
        /// the text a person reads under it.
        repository_git_programs: Option<ApprovalProjection>,
        /// The file change, as a person would be shown it.
        file: Option<FileApprovalRequest>,
        /// What answering "always" would hand out.
        grants: AdmissionGrants,
    },
    /// A change to who a child's parent is.
    Relationship(RelationshipApproval),
}

impl ApprovalSubject {
    /// What this approval is about.
    #[must_use]
    pub const fn kind(&self) -> ApprovalKind {
        match self {
            Self::Tool { .. } => ApprovalKind::Tool,
            Self::Relationship(_) => ApprovalKind::Relationship,
        }
    }

    /// The turn this is blocking, when it blocks one.
    #[must_use]
    pub const fn work_id(&self) -> Option<&OperationId> {
        match self {
            Self::Tool { work_id, .. } => Some(work_id),
            Self::Relationship(_) => None,
        }
    }

    /// The command projection, when there is one.
    #[must_use]
    pub const fn command(&self) -> Option<&ApprovalProjection> {
        match self {
            Self::Tool { command, .. } => command.as_ref(),
            Self::Relationship(_) => None,
        }
    }

    /// What the repository's git config would make the command run, when
    /// the child was asked about a command it would make run something.
    #[must_use]
    pub const fn repository_git_programs(&self) -> Option<&ApprovalProjection> {
        match self {
            Self::Tool {
                repository_git_programs,
                ..
            } => repository_git_programs.as_ref(),
            Self::Relationship(_) => None,
        }
    }

    /// The file review, when there is one.
    #[must_use]
    pub const fn file(&self) -> Option<&FileApprovalRequest> {
        match self {
            Self::Tool { file, .. } => file.as_ref(),
            Self::Relationship(_) => None,
        }
    }

    /// The proposed relationship change, when that is what this is.
    #[must_use]
    pub const fn relationship(&self) -> Option<&RelationshipApproval> {
        match self {
            Self::Tool { .. } => None,
            Self::Relationship(approval) => Some(approval),
        }
    }

    /// Whether an Always answer must pass through the waiting host's policy.
    #[must_use]
    pub fn requires_grant_review(&self) -> bool {
        self.admission_grants().is_some_and(AdmissionGrants::requires_review)
    }

    /// What answering "always" would hand out.
    #[must_use]
    pub fn grants(&self) -> &[SessionGrant] {
        match self {
            Self::Tool { grants, .. } => grants.as_slice(),
            Self::Relationship(_) => &[],
        }
    }

    /// The same grants, still carrying the proof that they were admitted.
    ///
    /// [`None`] for a relationship, which hands out nothing. Reading them back
    /// through here is what keeps a caller from rebuilding an [`AdmissionGrants`]
    /// out of grants that already passed admission, which would let a validation
    /// this record has already done fail a second time.
    #[must_use]
    pub const fn admission_grants(&self) -> Option<&AdmissionGrants> {
        match self {
            Self::Tool { grants, .. } => Some(grants),
            Self::Relationship(_) => None,
        }
    }
}

/// An approval as it is offered to the record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalInput {
    /// What this approval is called.
    pub id: OperationId,
    /// The child that needs it.
    pub child_id: SessionId,
    /// The session at the top of that child's tree.
    pub root_id: SessionId,
    /// What is being asked about.
    pub subject: ApprovalSubject,
    /// The digest of the request this stands for.
    pub prepared_fingerprint: PreparedFingerprint,
    /// The one line a person is shown.
    pub label: DeliveryContent,
    /// Why it is being asked, when there is more to say.
    pub explanation: Option<DeliveryContent>,
    /// When it was asked.
    pub created_at_ms: UnixMillis,
}

impl ApprovalInput {
    /// The digest this approval is the same approval by.
    #[must_use]
    pub fn identity_fingerprint(&self) -> IdentityFingerprint {
        identity_fingerprint(IdentityParts {
            id: &self.id,
            child_id: &self.child_id,
            root_id: &self.root_id,
            subject: &self.subject,
            prepared_fingerprint: self.prepared_fingerprint,
            label: &self.label,
            explanation: self.explanation.as_ref(),
        })
    }

    /// Whether the file review this carries renders inside a request's footprint.
    #[must_use]
    pub fn projection_fits(&self) -> bool {
        file_review_fits(
            self.label.as_str(),
            self.explanation.as_ref().map(DeliveryContent::as_str),
            self.subject.file(),
        )
    }
}

/// One approval a record holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// What this approval is called.
    pub id: OperationId,
    /// The child that needs it.
    pub child_id: SessionId,
    /// The session at the top of that child's tree.
    pub root_id: SessionId,
    /// What is being asked about.
    pub subject: ApprovalSubject,
    /// The digest of the request this stands for.
    pub prepared_fingerprint: PreparedFingerprint,
    /// The digest this approval is the same approval by.
    pub identity_fingerprint: IdentityFingerprint,
    /// The one line a person is shown.
    pub label: DeliveryContent,
    /// Why it is being asked, when there is more to say.
    pub explanation: Option<DeliveryContent>,
    /// Whether it has been answered, and how.
    pub resolution: ApprovalResolution,
    /// When it was asked.
    pub created_at_ms: UnixMillis,
}

impl Approval {
    /// Takes an offered approval as one the record holds, unanswered.
    #[must_use]
    pub fn from_input(input: ApprovalInput) -> Self {
        let identity_fingerprint = input.identity_fingerprint();
        Self {
            id: input.id,
            child_id: input.child_id,
            root_id: input.root_id,
            subject: input.subject,
            prepared_fingerprint: input.prepared_fingerprint,
            identity_fingerprint,
            label: input.label,
            explanation: input.explanation,
            resolution: ApprovalResolution::Pending,
            created_at_ms: input.created_at_ms,
        }
    }

    /// What this approval is about.
    #[must_use]
    pub const fn kind(&self) -> ApprovalKind {
        self.subject.kind()
    }

    /// Where it has got to.
    #[must_use]
    pub const fn status(&self) -> ApprovalStatus {
        self.resolution.status()
    }

    /// Whether it could still authorize something.
    ///
    /// An approval allowed once stays live until it is spent, which is why this
    /// is not the same question as whether it is still unanswered.
    #[must_use]
    pub const fn is_live(&self) -> bool {
        matches!(self.status(), ApprovalStatus::Pending | ApprovalStatus::AllowedOnce)
    }

    /// Whether the file review this carries renders inside a request's footprint.
    #[must_use]
    pub fn projection_fits(&self) -> bool {
        file_review_fits(
            self.label.as_str(),
            self.explanation.as_ref().map(DeliveryContent::as_str),
            self.subject.file(),
        )
    }

    /// What one answer to this approval means.
    ///
    /// Pure: the caller has to commit the resulting state, and for an "always" the root's
    /// grants and generation with it, before waking whoever is waiting.
    #[must_use]
    pub fn decide(&self, response: &ApprovalResponse, context: ApprovalContext) -> ApprovalDecision {
        if self.id != response.request_id {
            return ApprovalDecision::Reject(ApprovalRejection::Stale);
        }
        if self.child_id != response.child_id {
            return ApprovalDecision::Reject(ApprovalRejection::WrongChild);
        }
        if !self.resolution.is_pending() {
            return ApprovalDecision::Reject(ApprovalRejection::Resolved);
        }
        if !context.attached {
            return ApprovalDecision::Reject(ApprovalRejection::Detached);
        }
        if context.child_cancelled {
            return ApprovalDecision::Reject(ApprovalRejection::Cancelled);
        }
        if context.child_closed {
            return ApprovalDecision::Reject(ApprovalRejection::Closed);
        }
        match response.decision {
            PromptAnswer::Once => ApprovalDecision::AcceptOnce,
            PromptAnswer::Always => {
                if self.subject.grants().is_empty() {
                    ApprovalDecision::Reject(ApprovalRejection::Invalid)
                } else {
                    ApprovalDecision::AcceptAlways
                }
            }
            PromptAnswer::Deny => ApprovalDecision::Deny,
        }
    }

    /// Writes an answer down.
    ///
    /// A revision is a record generation and generations start at one, so that check moved onto
    /// the parameter's type.
    ///
    /// # Errors
    ///
    /// [`MutationError::ApprovalConflict`] when somebody already answered, and
    /// [`MutationError::InvalidApproval`] when the decision is a rejection, which
    /// is not an answer to write down.
    pub fn apply(
        &mut self,
        decision: ApprovalDecision,
        timestamp_ms: UnixMillis,
        revision: NonZeroU64,
    ) -> Result<(), MutationError> {
        if !self.resolution.is_pending() {
            return Err(MutationError::ApprovalConflict);
        }
        let status = match decision {
            ApprovalDecision::AcceptOnce => ResolvedStatus::AllowedOnce,
            ApprovalDecision::AcceptAlways => ResolvedStatus::AllowedAlways,
            ApprovalDecision::Deny => ResolvedStatus::Denied,
            ApprovalDecision::Reject(_) => return Err(MutationError::InvalidApproval),
        };
        self.resolve(status, timestamp_ms, revision);
        Ok(())
    }

    /// The digest this approval would be given if it were offered now.
    ///
    /// Nothing else ever wants the offered shape back, so the round trip is this question and
    /// nothing more.
    #[must_use]
    pub fn recomputed_identity_fingerprint(&self) -> IdentityFingerprint {
        identity_fingerprint(IdentityParts {
            id: &self.id,
            child_id: &self.child_id,
            root_id: &self.root_id,
            subject: &self.subject,
            prepared_fingerprint: self.prepared_fingerprint,
            label: &self.label,
            explanation: self.explanation.as_ref(),
        })
    }

    /// Writes down an answer nobody gave, because the work it belonged to ended.
    pub fn resolve(&mut self, status: ResolvedStatus, at: UnixMillis, revision: NonZeroU64) {
        self.resolution = ApprovalResolution::Resolved { status, at, revision };
    }
}

/// Whether one approval had to be registered or was already there.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RegisterApproval {
    /// It was not there, and now it is.
    Registered,
    /// The same approval was already there, byte for byte.
    Replay,
}

/// A snapshot of what a child is currently allowed to do.
///
/// Borrowed rather than owned because this is read to settle one call and then
/// dropped: the record it was taken from outlives it at every call site.
#[derive(Debug, Clone, Copy)]
pub struct LiveAuthority<'call> {
    /// The record generation this snapshot was taken at.
    pub generation: u64,
    /// The session at the top of the tree.
    pub root_id: &'call SessionId,
    /// The tools the child may call.
    pub tools: &'call [ToolName],
    /// The integration tools the child may call.
    pub integrations: &'call [ToolName],
    /// The stored rules.
    pub rules: &'call PermissionRuleSet,
    /// What the user already approved this session.
    pub grants: &'call SessionGrants,
    /// How much the user wants to be asked.
    pub permission_mode: PermissionMode,
}

impl LiveAuthority<'_> {
    /// What this snapshot says about one call.
    #[must_use]
    pub fn decide(
        &self,
        workspace_root: &WorkspaceRoot,
        tool: &ToolName,
        target: &CallTarget,
        kind: TargetKind,
    ) -> ToolAuthorityDecision {
        if !self.tools.contains(tool) && !self.integrations.contains(tool) {
            return ToolAuthorityDecision::Unavailable;
        }
        if self.permission_mode == PermissionMode::Yolo {
            return ToolAuthorityDecision::Allow;
        }
        let judged = Self::judged_as(tool, kind);
        match rule_decision_for(self.rules, workspace_root, &judged, target, kind) {
            RuleDecision::Allow => ToolAuthorityDecision::Allow,
            RuleDecision::Deny => ToolAuthorityDecision::Deny,
            RuleDecision::Ask | RuleDecision::None => {
                if self.grants.allows(&judged, target.as_str()) {
                    ToolAuthorityDecision::Allow
                } else {
                    ToolAuthorityDecision::Ask
                }
            }
        }
    }

    /// The tool the rules and grants are actually asked about.
    ///
    /// The terminal's working directory is judged as a command, because that is
    /// the permission a person granted when they allowed the command to run.
    fn judged_as(tool: &ToolName, kind: TargetKind) -> ToolName {
        if kind == TargetKind::CommandCwd && tool.as_str() == TERMINAL_TOOL {
            return const { ToolName::from_static(RUN_COMMAND_TOOL) };
        }
        tool.clone()
    }
}

/// What a live authority snapshot says about one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ToolAuthorityDecision {
    /// Go ahead.
    Allow,
    /// A person has to answer first.
    Ask,
    /// Refused.
    Deny,
    /// The child does not have this tool at all.
    Unavailable,
}

impl ToolAuthorityDecision {
    /// The spelling this decision is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Ask => "ask",
            Self::Deny => "deny",
            Self::Unavailable => "unavailable",
        }
    }
}

/// One answer somebody sent back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalResponse {
    /// The approval being answered.
    pub request_id: OperationId,
    /// The child the answerer believes it belongs to.
    pub child_id: SessionId,
    /// What they said.
    pub decision: PromptAnswer,
    /// When they said it.
    pub timestamp_ms: UnixMillis,
}

/// What was true of the child when an answer arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ApprovalContext {
    /// Whether the child still has a parent.
    pub attached: bool,
    /// Whether somebody stopped the child.
    pub child_cancelled: bool,
    /// Whether the child is gone.
    pub child_closed: bool,
}

/// Why an answer was not taken.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalRejection {
    /// It answers a different approval.
    Stale,
    /// It names a different child.
    WrongChild,
    /// The child has no parent to have asked it.
    Detached,
    /// Somebody stopped the child.
    Cancelled,
    /// The child is gone.
    Closed,
    /// Somebody already answered.
    Resolved,
    /// The answer cannot mean anything here.
    Invalid,
}

impl ApprovalRejection {
    /// The spelling this rejection is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stale => "stale",
            Self::WrongChild => "wrong_child",
            Self::Detached => "detached",
            Self::Cancelled => "cancelled",
            Self::Closed => "closed",
            Self::Resolved => "resolved",
            Self::Invalid => "invalid",
        }
    }
}

/// What one answer to an approval means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ApprovalDecision {
    /// The answer was not taken.
    Reject(ApprovalRejection),
    /// Allowed, for this call only.
    AcceptOnce,
    /// Allowed, and the grants go to the root.
    AcceptAlways,
    /// Refused.
    Deny,
}

/// Why a pending approval stops being one without anybody answering it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Invalidation {
    /// Somebody stopped the work it belonged to.
    Cancelled,
    /// The work it belonged to ended.
    Stale,
}

impl Invalidation {
    /// The status this writes down.
    #[must_use]
    pub const fn status(self) -> ResolvedStatus {
        match self {
            Self::Cancelled => ResolvedStatus::Cancelled,
            Self::Stale => ResolvedStatus::Stale,
        }
    }

    /// What canonical work state says about an approval still waiting on it.
    ///
    /// [`None`] while the turn could still reach the call. A turn that is not in
    /// the queue at all is stale rather than unknown: the queue is the whole
    /// truth about work, so a turn missing from it has ended.
    #[must_use]
    pub fn for_work(queue: &[QueuedMessage], work_id: &OperationId) -> Option<Self> {
        for work in queue {
            if &work.id != work_id {
                continue;
            }
            return match work.status {
                QueueStatus::Cancelled => Some(Self::Cancelled),
                QueueStatus::Completed | QueueStatus::Failed | QueueStatus::Interrupted => Some(Self::Stale),
                QueueStatus::Pending | QueueStatus::Running | QueueStatus::AwaitingApproval => None,
            };
        }
        Some(Self::Stale)
    }
}

/// Everything one approval's identity is built from.
///
/// Bundled because the digest is built the same way from an offered approval and
/// from a stored one, and seven loose parameters is not a signature.
struct IdentityParts<'a> {
    id: &'a OperationId,
    child_id: &'a SessionId,
    root_id: &'a SessionId,
    subject: &'a ApprovalSubject,
    prepared_fingerprint: PreparedFingerprint,
    label: &'a DeliveryContent,
    explanation: Option<&'a DeliveryContent>,
}

/// The digest two approvals are the same approval by.
///
/// Grants are hashed as a sorted set, so the same permission scope replays no
/// matter what order it was offered in.
fn identity_fingerprint(parts: IdentityParts<'_>) -> IdentityFingerprint {
    let explanation = parts.explanation.map(DeliveryContent::as_str);
    let mut hasher = ContentHasher::new();
    hasher.update(b"trogonai.subagent.approval-identity.v2\0");
    hash_string(&mut hasher, parts.subject.kind().label());
    hash_string(&mut hasher, parts.id.as_str());
    hash_string(&mut hasher, parts.child_id.as_str());
    hash_string(&mut hasher, parts.root_id.as_str());
    hash_optional_string(&mut hasher, parts.subject.work_id().map(OperationId::as_str));
    match parts.subject.relationship() {
        Some(relationship) => {
            hasher.update(b"relationship\0");
            hash_string(&mut hasher, relationship.action().label());
            hash_string(&mut hasher, relationship.prospective_parent_id().as_str());
            hash_string(&mut hasher, relationship.operation_id().as_str());
        }
        None => hasher.update(b"no-relationship\0"),
    }
    hasher.update(parts.prepared_fingerprint.as_bytes());
    hash_string(&mut hasher, parts.label.as_str());
    hash_optional_string(&mut hasher, explanation);
    if let Some(command) = parts.subject.command() {
        hasher.update(b"command-projection\0");
        hash_string(&mut hasher, command.as_str());
    }
    if let Some(programs) = parts.subject.repository_git_programs() {
        hasher.update(b"repository-git-programs\0");
        hash_string(&mut hasher, programs.as_str());
    }
    if parts.subject.requires_grant_review() {
        hasher.update(b"grant-review-required\0");
    }
    hash_normalized_grants(&mut hasher, parts.subject.grants());
    if let Some(file) = parts.subject.file() {
        hasher.update(b"file-projection\0");
        let projection = PreparedFingerprint::of_file_projection(parts.label.as_str(), explanation, file);
        hasher.update(projection.as_bytes());
        if let FileApprovalScope::ExternalTree(path) = file.scope() {
            hash_string(&mut hasher, path);
        }
    }
    IdentityFingerprint::from(hasher.finish())
}

/// Whether a file review renders inside the footprint a request may take up.
fn file_review_fits(label: &str, explanation: Option<&str>, file: Option<&FileApprovalRequest>) -> bool {
    let Some(file) = file else {
        return true;
    };
    let Ok(request) = PermissionRequest::new(0, label) else {
        return false;
    };
    let request = match explanation {
        Some(text) => match request.explaining(text) {
            Ok(request) => request,
            Err(_) => return false,
        },
        None => request,
    };
    request.without_amendment().about_a_file(file.clone()).is_ok()
}

#[cfg(test)]
mod live_authority_tests;
