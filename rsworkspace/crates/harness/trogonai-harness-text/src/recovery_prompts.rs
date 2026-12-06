//! Prompts the turn loop appends when a provider response must be recovered.

mod constants;
pub use constants::{
    ASSISTANT_PREFILL_RECOVERY, CONTINUE_AFTER_CONFIRMED_TOOL, CONTINUE_RESPONSE, RECONCILE_TOOL, REGENERATE_TOOL,
};

/// Which continuation prompt a resumed turn needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryConversationKind {
    /// Restart the interrupted response from the beginning.
    ContinueResponse,
    /// Recreate an incomplete tool call only if it is still needed.
    RegenerateTool,
    /// Continue from a confirmed tool result without repeating it.
    ContinueAfterConfirmedTool,
    /// Reconcile tool evidence before continuing.
    ReconcileTool,
}

/// The user message a resumed turn appends for its recovery strategy.
#[must_use]
pub const fn recovery_conversation_prompt(kind: RecoveryConversationKind) -> &'static str {
    match kind {
        RecoveryConversationKind::ContinueResponse => CONTINUE_RESPONSE,
        RecoveryConversationKind::RegenerateTool => REGENERATE_TOOL,
        RecoveryConversationKind::ContinueAfterConfirmedTool => CONTINUE_AFTER_CONFIRMED_TOOL,
        RecoveryConversationKind::ReconcileTool => RECONCILE_TOOL,
    }
}

#[cfg(test)]
mod tests;
