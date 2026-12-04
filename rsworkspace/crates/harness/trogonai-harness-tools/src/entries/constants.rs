pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

// The external-path sentence is the shared one, kept whole: it is the model's
// only account of what it may reach outside the workspace.
pub(super) const FILE_INFO_DESCRIPTION: &str = concat!(
    "Show whether a path exists, its type, size, and modified time. ",
    trogonai_harness_tool_text::external_paths!()
);

pub(super) const FILE_PATH_DESCRIPTION: &str = "Path to inspect.";
