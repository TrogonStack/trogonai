use trogonai_harness_contracts::ToolRisk;

/// What a `read_tool_result` call risks.
pub const READ_TOOL_RESULT_RISK: ToolRisk = ToolRisk::ReadOnly;

/// How much of a stored result a call that names no window gets.
pub const READ_DEFAULT_BYTES: usize = 8 * 1024;

/// The most of a stored result one call can ask for, whatever it asks for.
pub const READ_MAX_BYTES: usize = 64 * 1024;

pub(super) const TOOL: &str = "read_tool_result";

pub(super) const DESCRIPTION: &str = "Read more of a large result from this session that a preview said was stored under a handle, by byte or line range, or by literal line query.";

pub(super) const NO_STORE: &str = "No active session tool-result store is available.";

pub(super) const NOT_FOUND_ADVICE: &str = "No exact match exists in the active tool-result store; \
handles are session-scoped and must be copied exactly from the tool result preview.";
