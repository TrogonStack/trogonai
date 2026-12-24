/// Where this module's tracing goes.
pub(super) const TRACE_SCOPE: &str = "mcp";

/// The longest a name shown to the model may be.
pub const MAX_TOOL_NAME_BYTES: usize = 64;

/// What a tool whose server said nothing about it is described as.
pub(super) const UNDESCRIBED: &str = "MCP tool";
