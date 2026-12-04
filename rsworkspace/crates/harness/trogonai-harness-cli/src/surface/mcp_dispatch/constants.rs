//! Constants for the `surface::mcp_dispatch` module.

use trogonai_harness_mcp::elicitation::Capabilities as McpElicitationCapabilities;

pub(super) const MCP_COMMAND_ELICITATION: McpElicitationCapabilities =
    McpElicitationCapabilities { form: true, url: true };
