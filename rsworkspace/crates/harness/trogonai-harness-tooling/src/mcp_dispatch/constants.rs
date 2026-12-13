/// What the model calls the catalogue search.
pub const MCP_SEARCH_TOOLS: &str = "mcp_search_tools";

/// What the model calls the search over MCP tools and installed skills.
pub const CAPABILITY_SEARCH: &str = "capability_search";

/// What the model calls the selection.
pub const MCP_SELECT_TOOL: &str = "mcp_select_tool";

/// Whether `name` is a search tool a turn can drop once every MCP tool is offered without it.
///
/// `mcp_select_tool` only reaches MCP tools, so it always can. `capability_search` also finds
/// installed skills, so it stays while the skills section left some out for size: then it is the
/// only way to find them.
#[must_use]
pub fn is_idle_search_tool(name: &str, skills_omitted: bool) -> bool {
    match name {
        MCP_SELECT_TOOL => true,
        CAPABILITY_SEARCH => !skills_omitted,
        _ => false,
    }
}
