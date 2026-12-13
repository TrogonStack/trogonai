use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{ReviewFeedback, ReviewRecord, SafetyReport};
use crate::{ModelRoute, SessionId, ToolId};

/// An exact resource handle registered by the host, never a model-selected path or URL.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ResourceId(String);

impl ResourceId {
    pub fn new(value: impl Into<String>) -> Result<Self, ToolFault> {
        let value = value.into();
        if value.is_empty()
            || value.len() > 128
            || !value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
        {
            return Err(ToolFault::InvalidConfiguration);
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ResourceId {
    type Error = ToolFault;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}
impl From<ResourceId> for String {
    fn from(value: ResourceId) -> Self {
        value.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub enum Effect {
    Observe,
    Modify,
    Send,
    Execute,
    UseCredential,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ReviewPlan {
    RulesOnly,
    DecisionModel,
    LanguageModel,
    Both,
    DecisionThenLanguageModel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum HumanReview {
    NotRequired,
    Required,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum UncertaintyHandling {
    Refuse,
    AskHuman,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ModelRejectionHandling {
    Refuse,
    AskHuman,
}

/// An administrative grant for one pinned adapter and its exact resource handles.
#[derive(Debug, Clone, Serialize)]
pub struct ToolGrant {
    pub(crate) id: String,
    pub(crate) revision: [u8; 32],
    pub(crate) input_schema: Value,
    pub(crate) resources: BTreeSet<ResourceId>,
    pub(crate) effects: BTreeSet<Effect>,
    pub(crate) review: ReviewPlan,
    pub(crate) human: HumanReview,
    pub(crate) uncertainty: UncertaintyHandling,
    pub(crate) model_rejection: ModelRejectionHandling,
    pub(crate) lifetime_millis: u64,
    pub(crate) result_bytes: usize,
}

impl ToolGrant {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: ToolId,
        revision: [u8; 32],
        input_schema: Value,
        resources: BTreeSet<ResourceId>,
        effects: BTreeSet<Effect>,
        review: ReviewPlan,
        human: HumanReview,
        lifetime_millis: u64,
        result_bytes: usize,
    ) -> Result<Self, ToolFault> {
        if revision == [0; 32]
            || resources.is_empty()
            || resources.len() > 64
            || effects.is_empty()
            || lifetime_millis == 0
            || lifetime_millis > 300_000
            || result_bytes == 0
        {
            return Err(ToolFault::InvalidConfiguration);
        }
        Ok(Self {
            id: id.as_str().into(),
            revision,
            input_schema,
            resources,
            effects,
            review,
            human,
            uncertainty: UncertaintyHandling::Refuse,
            model_rejection: ModelRejectionHandling::Refuse,
            lifetime_millis,
            result_bytes,
        })
    }

    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn with_uncertainty(mut self, handling: UncertaintyHandling) -> Self {
        self.uncertainty = handling;
        self
    }
    pub fn with_model_rejection(mut self, handling: ModelRejectionHandling) -> Self {
        self.model_rejection = handling;
        self
    }
    pub fn revision(&self) -> [u8; 32] {
        self.revision
    }
    pub fn input_schema(&self) -> &Value {
        &self.input_schema
    }
    pub fn resources(&self) -> &BTreeSet<ResourceId> {
        &self.resources
    }
    pub fn effects(&self) -> &BTreeSet<Effect> {
        &self.effects
    }
}

/// The host supplies user intent and earlier observations through this separate channel.
#[derive(Debug, Clone, Serialize)]
pub struct HostContext {
    pub user_intent: String,
    pub untrusted_observations: Value,
}

/// The trusted adapter resolves effects and resources, and pins the observed native state.
#[derive(Debug, Clone, Serialize)]
pub struct PreparedInfo {
    pub revision: [u8; 32],
    pub resources: BTreeSet<ResourceId>,
    pub effects: BTreeSet<Effect>,
    pub state_fingerprint: [u8; 32],
    /// A resolved leaf action can require approval even when its proxy grant does not.
    pub human_review: HumanReview,
    pub untrusted_evidence: Value,
}

pub trait PreparedCall: Send + Sync {
    fn info(&self) -> &PreparedInfo;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CallBinding(pub [u8; 32]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct CallId(pub(crate) u64);
impl CallId {
    pub fn get(self) -> u64 {
        self.0
    }
}

/// A monotonic host clock. Agent arguments never select time.
pub trait Clock: Send + Sync {
    fn now_millis(&self) -> u64;
}

/// Revocation remains available while a review or approval is awaiting a reply.
#[derive(Clone, Default)]
pub struct Control(Arc<AtomicBool>);
impl Control {
    pub fn revoke(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
    pub fn is_revoked(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

pub struct ExecutionGuard<'a> {
    pub(crate) session: &'a Control,
    pub(crate) call: &'a Control,
    pub(crate) clock: &'a dyn Clock,
    pub(crate) deadline: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionState {
    Ready,
    Revoked,
    Expired,
}

impl ExecutionGuard<'_> {
    pub fn check(&self) -> ExecutionState {
        if self.session.is_revoked() || self.call.is_revoked() {
            ExecutionState::Revoked
        } else if self.clock.now_millis() >= self.deadline {
            ExecutionState::Expired
        } else {
            ExecutionState::Ready
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revalidation {
    Current,
    Changed,
}

pub enum Execution {
    Executed(Value),
    Refused(ExecutionRefusal),
    /// The adapter cannot establish whether the effect happened. Do not retry automatically.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExecutionRefusal {
    StateChanged,
    Revoked,
    Expired,
    Unavailable,
}

/// A host adapter owns schema checks, native handles and credentials.
/// Enforce the existing platform and tool permissions before preparing an effect.
/// Preparation must not perform the proposed effect or trust model-supplied effect labels.
/// Execution consumes the prepared call. Recheck its handles and guard atomically with the effect.
/// Refuse adapters that cannot enforce the full grant, including subprocesses and network traffic.
#[async_trait::async_trait]
pub trait ToolExecutor: Send {
    type Prepared: PreparedCall;
    async fn prepare(&mut self, grant: &ToolGrant, arguments: &Value) -> Result<Self::Prepared, ToolFault>;
    async fn revalidate(&mut self, prepared: &Self::Prepared) -> Result<Revalidation, ToolFault>;
    async fn execute_if_current(&mut self, prepared: Self::Prepared, guard: ExecutionGuard<'_>) -> Execution;
}

/// A probability threshold supplied by host policy, not a claim that a model is correct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Probability(u16);
impl Probability {
    pub fn from_basis_points(value: u16) -> Result<Self, ToolFault> {
        if value > 10_000 {
            return Err(ToolFault::InvalidConfiguration);
        }
        Ok(Self(value))
    }
    pub fn basis_points(self) -> u16 {
        self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewStage {
    DecisionModel,
    LanguageModel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SafetyVerdict {
    NoVeto(Probability),
    Veto,
    Uncertain,
    Unavailable,
}

pub struct SafetyRequest<'a> {
    pub tool: &'a ToolId,
    pub arguments: &'a Value,
    pub context: &'a HostContext,
    pub prepared: &'a PreparedInfo,
}

/// Use the supplied route only. Bound requests, reject malformed replies, and grant no tools to the reviewer.
#[async_trait::async_trait]
pub trait SafetyReviewer: Send {
    async fn review(
        &mut self,
        stage: ReviewStage,
        route: &ModelRoute,
        request: &SafetyRequest<'_>,
    ) -> Result<SafetyReport, ToolFault>;
}

pub struct ApprovalRequest<'a> {
    pub session: &'a SessionId,
    pub call: CallId,
    pub binding: CallBinding,
    pub expires_at_millis: u64,
    pub reason: ApprovalReason,
    pub review: &'a ReviewRecord,
    pub action: SafetyRequest<'a>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalReason {
    PolicyRequired,
    ReviewerUncertain,
    ModelRejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Approval {
    Approved(CallBinding),
    /// A separate authenticated user response after displaying the original model rejection.
    OverrideModelRejection(CallBinding),
    Rejected,
}

/// Display the exact action through an authenticated host UI. Agent text is never an approval.
/// Automatic or session-wide grants cannot satisfy this interface.
#[async_trait::async_trait]
pub trait HumanApprover: Send {
    /// Use the existing host tool display before its approval prompt, including for blocked calls.
    async fn show_review(&mut self, review: &ReviewRecord) -> Result<(), ToolFault>;
    async fn approve(&mut self, request: &ApprovalRequest<'_>) -> Result<Approval, ToolFault>;
}

pub enum OutputDecision {
    Release(Value),
    Withhold,
}

/// A local deterministic scanner. It must not send output to another service.
pub trait OutputScanner: Send {
    fn scan(&mut self, tool: &ToolId, output: Value) -> Result<OutputDecision, ToolFault>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditPhase {
    Refused(Refusal),
    Admitted,
    Executed,
    OutputWithheld,
    OutcomeUnknown,
}

/// No prompts, arguments, targets, model names, or content hashes enter this receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AuditRecord {
    pub call: CallId,
    pub phase: AuditPhase,
}

/// Commit receipts to protected local storage. Failure before execution refuses the call.
#[async_trait::async_trait]
pub trait ToolAudit: Send {
    async fn record(&mut self, record: AuditRecord) -> Result<(), ToolFault>;
    /// Persist detailed outputs in protected local storage before an approval request.
    async fn record_review(&mut self, review: &ReviewRecord) -> Result<(), ToolFault>;
    /// Feedback never changes live grants or automatically becomes a training label.
    async fn record_feedback(&mut self, feedback: &ReviewFeedback) -> Result<(), ToolFault>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Refusal {
    Revoked,
    Expired,
    BudgetExhausted,
    UnknownTool,
    InvalidArguments,
    PayloadLimit,
    PreparationFailed,
    AdapterChanged,
    ScopeExceeded,
    MissingReviewRoute,
    ReviewVeto,
    ReviewUncertain,
    ReviewUnavailable,
    ApprovalRejected,
    ApprovalMismatch,
    ApprovalUnavailable,
    StateChanged,
    ExecutionUnavailable,
    AuditUnavailable,
    FeedbackMismatch,
}

impl Refusal {
    pub fn explanation(self) -> &'static str {
        match self {
            Self::Revoked => "The session or call was stopped.",
            Self::Expired => "The reviewed action expired.",
            Self::BudgetExhausted => "The session reached its call or review limit.",
            Self::UnknownTool => "This tool has no grant in the session.",
            Self::InvalidArguments => "The arguments do not match the registered tool schema.",
            Self::PayloadLimit => "The request or check output exceeds its size limit.",
            Self::PreparationFailed => "The host could not prepare this action safely.",
            Self::AdapterChanged => "The tool adapter or its target state differs from the registered version.",
            Self::ScopeExceeded => "The action needs resources or effects outside its grant.",
            Self::MissingReviewRoute => "The required review model has no approved route.",
            Self::ReviewVeto => "A review model recommends rejecting this action.",
            Self::ReviewUncertain => "A review model could not clear this action with the required certainty.",
            Self::ReviewUnavailable => "A required model review failed or returned an invalid result.",
            Self::ApprovalRejected => "The user rejected this action.",
            Self::ApprovalMismatch => "The approval does not match this exact action.",
            Self::ApprovalUnavailable => "The approval flow did not return a valid response.",
            Self::StateChanged => "The target changed after the action was reviewed.",
            Self::ExecutionUnavailable => "The host cannot execute the action within its grant.",
            Self::AuditUnavailable => "The private review record or its display is unavailable.",
            Self::FeedbackMismatch => "The feedback does not match a retained action in this session.",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ToolFault {
    #[error("invalid host-tool configuration")]
    InvalidConfiguration,
    #[error("host-tool service unavailable")]
    Unavailable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WithholdReason {
    Oversized,
    ScannerRefused,
    ScannerUnavailable,
    AuditUnavailable,
    Revoked,
    Expired,
}

pub enum ToolOutcome {
    Completed(Value),
    ExecutedOutputWithheld(WithholdReason),
    ExecutionUncertain,
}
pub struct ToolResult {
    pub call: CallId,
    pub outcome: ToolOutcome,
}
