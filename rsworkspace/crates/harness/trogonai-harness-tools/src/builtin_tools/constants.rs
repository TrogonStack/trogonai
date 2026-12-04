/// The tools a read-only role keeps.
///
/// Four ways of looking at a workspace and no way of touching it. Named rather
/// than derived from [`trogonai_harness_contracts::ToolRisk`]: a tool that happens not to
/// write today is not thereby something a role restricted to reading was
/// promised, and this list is the promise.
pub const READ_ONLY_TOOL_NAMES: [&str; 4] = ["read_file", "glob_files", "grep_files", "list_files"];
