use trogonai_harness_contracts::ToolRisk;

/// What the model calls the resource and prompt tool.
pub const MCP_FEATURES: &str = "mcp_features";

/// What asking a server what it publishes risks.
pub const MCP_FEATURES_RISK: ToolRisk = ToolRisk::ReadOnly;

/// The body a call comes back as when the server wanted an answer first.
pub const INPUT_REQUIRED_FAILURE: &str = "{\"error\":\"McpInputRequired\"}";

/// The most JSON a prompt's arguments may serialize to.
pub(super) const MAX_ARGUMENTS_JSON_BYTES: usize = 64 * 1024;

/// The most already-settled arguments a completion may carry.
pub(super) const MAX_CONTEXT_ARGUMENTS: usize = 128;

/// The most text those settled arguments may add up to.
pub(super) const MAX_CONTEXT_BYTES: usize = 128 * 1024;

/// Every field this tool reads. Anything else is a misunderstanding, not a hint.
pub(super) const KNOWN_FIELDS: [&str; 9] = [
    "action",
    "server",
    "uri",
    "uri_template",
    "prompt",
    "argument",
    "value",
    "arguments",
    "context",
];
