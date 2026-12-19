//! Adapter interfaces that exchange review records with the host.

use super::{
    Approval, ApprovalReason, AuditRecord, CallBinding, CallId, ReviewFeedback, ReviewRecord, ReviewStage,
    SafetyReport, SafetyRequest, ToolError,
};
use crate::{ModelRoute, SessionId};

/// Use the supplied route only. Bound requests, reject malformed replies, and grant no tools to the reviewer.
#[async_trait::async_trait]
pub trait SafetyReviewer: Send {
    async fn review(
        &mut self,
        stage: ReviewStage,
        route: &ModelRoute,
        request: &SafetyRequest<'_>,
    ) -> Result<SafetyReport, ToolError>;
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

/// Display the exact action through an authenticated host UI. Agent text is never an approval.
/// Automatic or session-wide grants cannot satisfy this interface.
#[async_trait::async_trait]
pub trait HumanApprover: Send {
    /// Use the existing host tool display before its approval prompt, including for blocked calls.
    async fn show_review(&mut self, review: &ReviewRecord) -> Result<(), ToolError>;
    async fn approve(&mut self, request: &ApprovalRequest<'_>) -> Result<Approval, ToolError>;
}

/// Commit receipts to protected local storage. Failure before execution refuses the call.
#[async_trait::async_trait]
pub trait ToolAudit: Send {
    async fn record(&mut self, record: AuditRecord) -> Result<(), ToolError>;
    /// Persist detailed outputs in protected local storage before an approval request.
    async fn record_review(&mut self, review: &ReviewRecord) -> Result<(), ToolError>;
    /// Feedback never changes live grants or automatically becomes a training label.
    async fn record_feedback(&mut self, feedback: &ReviewFeedback) -> Result<(), ToolError>;
}
