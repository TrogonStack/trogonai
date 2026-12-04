pub(super) const ACP_TRACE_SCOPE: &str = "acp";

pub(super) const MAX_UPDATE_CONTENT_BYTES: usize = 200;

pub(super) const SHELL_OUTPUT_CUT_MARKER: &str = "... output truncated ...";

/// The runtime's own discovery or bookkeeping steps, which a host may want to hide.
pub(super) const INTERNAL_TOOL_NAMES: &[&str] = &["capability_search", "mcp_select_tool", "read_tool_result"];
