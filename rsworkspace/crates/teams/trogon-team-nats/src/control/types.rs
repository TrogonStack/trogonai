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
    /// One of `pause`, `resume`, or `cancel`.
    pub action: String,
    /// Nonblank human-readable reason recorded with the durable decision.
    pub reason: String,
}

/// Current operator-control view of a handoff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlState {
    /// Monotonic domain revision. Fresh handoffs start at `1`.
    pub revision: u64,
    /// One of `active`, `paused`, or `cancelled`.
    pub status: String,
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
