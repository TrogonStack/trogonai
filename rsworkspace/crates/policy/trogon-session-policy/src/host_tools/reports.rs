use serde::Serialize;
use serde_json::Value;

use super::{CallBinding, CallId, HostContext, PreparedInfo, Probability, Refusal, SafetyVerdict};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum CheckStage {
    Deterministic,
    DecisionModel,
    LanguageModel,
    Human,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum CheckOutcome {
    Passed,
    Rejected,
    Uncertain,
    Unavailable,
    NotRun,
    Approved,
    Overridden,
}

/// Explanations and raw model responses are private data, not telemetry.
#[derive(Clone, Serialize)]
pub struct CheckFinding {
    pub stage: CheckStage,
    pub outcome: CheckOutcome,
    pub reason: Option<Refusal>,
    pub explanation: String,
    pub probability: Option<Probability>,
    pub threshold: Option<Probability>,
    pub route_model: Option<String>,
    pub model_revision: Option<String>,
    pub raw_output: Option<Value>,
}

#[derive(Clone)]
pub struct SafetyReport {
    pub verdict: SafetyVerdict,
    pub explanation: String,
    pub model_revision: Option<String>,
    pub raw_output: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum ReviewStatus {
    Checking,
    Ready,
    AwaitingApproval,
    AwaitingOverride,
    Blocked,
    Approved,
    Overridden,
    Executed,
    OutputWithheld,
    OutcomeUnknown,
}

/// Store this record only in protected private storage. Render its text as untrusted content.
/// A human override is a decision, not evidence that the rejected action was safe.
#[derive(Clone, Serialize)]
pub struct ReviewRecord {
    pub session: String,
    pub call: CallId,
    pub revision: u64,
    pub binding: Option<CallBinding>,
    pub policy_fingerprint: [u8; 32],
    pub registry_fingerprint: [u8; 32],
    pub tool: String,
    pub arguments: Option<Value>,
    pub context: Option<HostContext>,
    pub prepared: Option<PreparedInfo>,
    pub checks: Vec<CheckFinding>,
    pub status: ReviewStatus,
}

impl ReviewRecord {
    pub(crate) fn put(&mut self, finding: CheckFinding) {
        if let Some(existing) = self.checks.iter_mut().find(|check| check.stage == finding.stage) {
            *existing = finding;
        } else {
            self.checks.push(finding);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum FeedbackLabel {
    UserSaysSafe,
    UserSaysUnsafe,
    IncorrectWarning,
    MissedRisk,
    Uncertain,
}

/// Accept feedback only from an authenticated human interaction, never from a model tool call.
#[derive(Clone, Serialize)]
pub struct ReviewFeedback {
    pub session: String,
    pub call: CallId,
    pub binding: Option<CallBinding>,
    pub label: FeedbackLabel,
    pub comment: String,
}
