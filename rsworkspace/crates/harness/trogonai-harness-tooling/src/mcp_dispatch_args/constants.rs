use trogonai_harness_contracts::ToolRisk;

/// What searching or selecting an MCP tool risks.
pub const MCP_DISPATCH_RISK: ToolRisk = ToolRisk::ReadOnly;

/// What either meta-tool says when there is no MCP runtime behind it.
pub const NO_MCP_RUNTIME: &str = "No MCP runtime is available.";
