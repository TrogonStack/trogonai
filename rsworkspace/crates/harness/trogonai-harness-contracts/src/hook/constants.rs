/// Longest handler name the runtime will register.
pub const MAX_HANDLER_NAME_BYTES: usize = 128;

/// Longest reason a handler may give for blocking a tool call.
pub const MAX_HOOK_REASON_BYTES: usize = 4 * 1024;

/// Longest continuation context a handler may ask a turn to carry.
pub const MAX_HOOK_CONTEXT_BYTES: usize = 64 * 1024;

/// Longest rewritten argument document a handler may return.
pub const MAX_HOOK_ARGUMENTS_JSON_BYTES: usize = 1024 * 1024;

/// Longest system prompt or turn guidance a `PrepareRequest` handler may return.
pub const MAX_HOOK_INSTRUCTIONS_BYTES: usize = 1024 * 1024;

/// The prefix every hook-requested continuation carries.
pub const CONTINUATION_PREFIX: &str = "Continue the turn. trogonai hook context:\n";
