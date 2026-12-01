/// Why a command was escalated to a review.
pub const COMMAND_ESCALATION: &str = "command_requires_approval";

/// Why any other call was escalated to a review.
pub const TOOL_ESCALATION: &str = "tool_requires_approval";

/// Why a call to a tool that arrived over a protocol was escalated.
pub const DYNAMIC_ESCALATION: &str = "selected_dynamic_mcp_requires_approval";
