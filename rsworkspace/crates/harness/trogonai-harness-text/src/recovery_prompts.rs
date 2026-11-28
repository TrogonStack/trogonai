//! Prompts the turn loop appends when a provider response must be recovered.

/// Continuation prompt after a completed tool result.
pub const ASSISTANT_PREFILL_RECOVERY: &str = "Continue from the preceding tool result.";

/// Prompt to restart an interrupted response without repeating completed tool actions.
pub const CONTINUE_RESPONSE: &str = "The previous response was interrupted. Restart that response from the beginning using the completed tool results above. Do not repeat completed tool actions.";

/// Prompt to reconsider an incomplete tool call that was never executed.
pub const REGENERATE_TOOL: &str = "The previous response ended during an incomplete tool call. trogonai did not execute that call. Recreate it only if it is still needed.";

/// Continuation prompt after a confirmed tool effect.
pub const CONTINUE_AFTER_CONFIRMED_TOOL: &str =
    "Continue from the confirmed tool result above without repeating the tool.";

/// Prompt to reconcile uncertain tool effects before continuing.
pub const RECONCILE_TOOL: &str = "Reconcile the available tool evidence above before continuing. Do not repeat the tool unless the evidence proves it is safe.";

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
mod tests {
    use super::*;

    #[test]
    fn recovery_conversation_prompts_match_the_contract_literals() {
        assert_eq!(
            recovery_conversation_prompt(RecoveryConversationKind::ContinueResponse),
            CONTINUE_RESPONSE
        );
        assert_eq!(
            recovery_conversation_prompt(RecoveryConversationKind::RegenerateTool),
            REGENERATE_TOOL
        );
        assert_eq!(
            recovery_conversation_prompt(RecoveryConversationKind::ContinueAfterConfirmedTool),
            CONTINUE_AFTER_CONFIRMED_TOOL
        );
        assert_eq!(
            recovery_conversation_prompt(RecoveryConversationKind::ReconcileTool),
            RECONCILE_TOOL
        );
    }
}
