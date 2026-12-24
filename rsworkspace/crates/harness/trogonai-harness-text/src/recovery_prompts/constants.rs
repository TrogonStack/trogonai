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
