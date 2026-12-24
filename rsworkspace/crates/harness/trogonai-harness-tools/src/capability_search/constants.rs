pub(super) const DESCRIPTION: &str = "Find installed skills and configured MCP tools for a described capability. Optionally restrict MCP results to one exact configured server. Results describe this query; no_match does not rule out another query. Use returned skill locations with skill. Matching MCP schemas are loaded automatically within the schema budget; call advertised tools directly or use mcp_select_tool for explicit selection. Do not guess identities.";

pub(super) const QUERY_DESCRIPTION: &str = "Natural-language capability needed for the current task.";

pub(super) const SERVER_DESCRIPTION: &str = "Optional exact configured MCP server alias.";

pub(super) const TOOL: &str = "capability_search";
