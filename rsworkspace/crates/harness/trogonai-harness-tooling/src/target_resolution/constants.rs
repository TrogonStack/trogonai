/// The tool whose reach outside the workspace is a refusal rather than a
/// question.
pub(super) const SEARCH_TOOL: &str = "semantic_search";

/// The two tools that name two paths, and so have no single missing one.
pub(super) const TWO_PATH_TOOLS: [&str; 2] = ["rename_file", "copy_file"];
