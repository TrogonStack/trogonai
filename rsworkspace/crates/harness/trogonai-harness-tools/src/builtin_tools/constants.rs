use trogonai_harness_types::ToolName;

use crate::tool_schema::shipped_name;

/// The tools a read-only role keeps.
///
/// Four ways of looking at a workspace and no way of touching it. Named rather
/// than derived from [`trogonai_harness_contracts::ToolRisk`]: a tool that happens not to
/// write today is not thereby something a role restricted to reading was
/// promised, and this list is the promise.
pub const READ_ONLY_TOOL_NAMES: [&str; 4] = ["read_file", "glob_files", "grep_files", "list_files"];

/// [`READ_ONLY_TOOL_NAMES`] as tool names, built when the crate is.
///
/// Destructured by length, so a name added to the list fails the build here
/// until it is added below.
pub(super) const READ_ONLY_TOOLS: [ToolName; READ_ONLY_TOOL_NAMES.len()] = {
    let [read, glob, grep, list] = READ_ONLY_TOOL_NAMES;
    [
        shipped_name(read),
        shipped_name(glob),
        shipped_name(grep),
        shipped_name(list),
    ]
};
