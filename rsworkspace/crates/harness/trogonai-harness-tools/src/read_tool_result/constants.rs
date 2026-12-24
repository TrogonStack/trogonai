use trogonai_harness_contracts::ToolRisk;

/// What a `read_tool_result` call risks.
pub const READ_TOOL_RESULT_RISK: ToolRisk = ToolRisk::ReadOnly;

/// How much of a stored result a call that names no window gets.
pub const READ_DEFAULT_BYTES: usize = 8 * 1024;

/// The most of a stored result one call can ask for, whatever it asks for.
pub const READ_MAX_BYTES: usize = 64 * 1024;

pub(super) const TOOL: &str = "read_tool_result";

pub(super) const DESCRIPTION: &str = "Read more of a large tool result that a preview stored under a handle. Pass the handle exactly as the preview printed it; handles belong to this session and are not file paths. Read a byte range with start_byte and byte_count (default 8 KiB, at most 64 KiB), or pass query to find lines containing that literal text. Not for results shown in full or files on disk.";

pub(super) const NO_STORE: &str = "No active session tool-result store is available.";

pub(super) const NOT_FOUND_ADVICE: &str = "No exact match exists in the active tool-result store; \
handles are session-scoped and must be copied exactly from the tool result preview.";
