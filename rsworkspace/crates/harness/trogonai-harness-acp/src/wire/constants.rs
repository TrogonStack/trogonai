/// The notification this agent sends a client carrying one hook event.
pub const HOOK_METHOD: &str = "_libtrogonai/hook";

/// The request this agent sends a client to run one of its host tools.
pub const TOOL_CALL_METHOD: &str = "_libtrogonai/tool_call";

/// The notification this agent sends a client when an idle session's `wake`
/// hooks found new context and a `session/prompt` would deliver it.
pub const CONTEXT_PENDING_METHOD: &str = "_libtrogonai/context_pending";
