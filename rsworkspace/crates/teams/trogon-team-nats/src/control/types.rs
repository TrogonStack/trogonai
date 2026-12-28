use super::{ControlError, action::require_action};

/// Operator command against one peer handoff's control stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlCommand {
    /// Authenticated actor the parent already verified as a Project admin.
    pub actor: String,
    /// Domain revision the caller observed before issuing this command.
    pub expected_revision: u64,
    /// Caller-stable identity so a retry of the same decision is idempotent.
    /// Console supplies a hyphenated UUID from `crypto.randomUUID()`.
    pub request_id: String,
    /// One of `pause`, `resume`, `cancel`, `request_review`, `approve_delivery`,
    /// `approve_turn_2`, or `approve_turn_3`.
    pub action: String,
    /// Nonblank human-readable reason recorded with the durable decision.
    pub reason: String,
}

/// Current operator-control view of a handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlState {
    /// Monotonic domain revision. Fresh handoffs start at `1`.
    pub revision: u64,
    /// One of `active`, `paused`, `awaiting_review`, or `cancelled`.
    pub status: String,
    /// Highest turn authorization recorded by `approve_turn_*`, if any.
    pub approved_turn: Option<u32>,
}

/// One durable operator decision. No request ID or peer body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlDecision {
    /// Domain revision after this decision was applied.
    pub revision: u64,
    /// One of `pause`, `resume`, `cancel`, `request_review`, `approve_delivery`,
    /// `approve_turn_2`, or `approve_turn_3`.
    pub action: String,
    /// Authenticated actor recorded with the decision.
    pub actor_id: String,
    /// Human-readable reason recorded with the decision.
    pub reason: String,
    /// Wall-clock time the decision was appended, in Unix milliseconds.
    pub timestamp_ms: u64,
}

/// Newest-first page of operator decisions for one handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlHistoryPage {
    /// At most 20 decisions, newest first.
    pub decisions: Vec<ControlDecision>,
    /// Oldest revision in this page when earlier decisions remain; otherwise `0`.
    pub next_before_revision: u64,
}
impl ControlCommand {
    pub(super) fn validate(&self) -> Result<(), ControlError> {
        if self.expected_revision == 0
            || self.actor.trim().is_empty()
            || self.actor.len() > 1024
            || self.reason.trim().is_empty()
            || self.reason.len() > 4096
            || self.request_id.trim().is_empty()
            || self.request_id.len() > 256
        {
            return Err(ControlError::Invalid);
        }
        require_action(&self.action)?;
        Ok(())
    }
}
