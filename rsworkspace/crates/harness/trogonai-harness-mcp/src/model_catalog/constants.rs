pub(super) const MAX_PROMPT_BYTES: usize = 4 * 1024;

pub(super) const HEADER: &str = concat!(
    "Configured MCP servers visible to this model turn are listed below.\n",
    "A listed server is not a reason to use MCP. Use capability_search only when the task clearly needs a capability not already available locally. Pass the task and an optional exact server name. Call tools advertised after search directly. Use mcp_select_tool when a relevant result is not yet callable. Use returned identities and refine the query when needed.\n",
    "<mcp_servers>\n",
);

pub(super) const FOOTER: &str = "</mcp_servers>\n";

pub(super) const EMPTY_ENTRY: &str = "  <none />\n";

pub(super) const MAX_CHANGE_NOTICE_TRANSITIONS: usize = 8;

pub(super) const CHANGE_NOTICE_HEADER: &str = "MCP server availability changed since earlier in this session:\n";

pub(super) const CHANGE_NOTICE_FOOTER: &str = "The <mcp_servers> section above is current. Treat earlier claims in this conversation that a listed server required authentication or was unavailable as outdated; re-run capability_search before concluding a server cannot be used.\n";
