/// What the model is told a selected dynamic tool is.
pub const DYNAMIC_TOOL_DESCRIPTION: &str = "Selected dynamic MCP tool.";

/// What the model is told ahead of the answer to a call that repeats an interrupted one.
pub const REPEATED_CALL_NOTE: &str = "[This call was sent as a repeat of the identical call that was interrupted, with \
the same idempotency key. A server that honors the key applies the action only once and may return the first call's \
result. To apply the action a second time, make the call again.]\n\n";
