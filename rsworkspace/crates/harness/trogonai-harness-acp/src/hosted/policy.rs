//! A launcher may further restrict the client's opt-in context fitting.

/// Advice after a confirmed opening context overflow.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RecoveryAdvice {
    /// Surface the original provider failure.
    Stop,
    /// Ask for a new approval with all expendable history removed.
    RetryShorter,
}

/// Only numeric bounds cross the policy boundary. ACP owns the messages and approvals.
pub trait HostedPolicy: Send + Sync {
    /// Return at most the remaining budget, or refuse this call.
    fn history_budget(&self, available_tokens: u64, removable_messages: u32) -> Option<u64>;

    /// Veto or retain the single native recovery opportunity.
    fn recover_overflow(&self, status: u16, removable_messages: u32) -> RecoveryAdvice;
}
