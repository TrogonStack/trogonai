//! Whether a tool name the model asked for is one an MCP server actually has.

use trogonai_harness_mcp::runtime::{Access, DynamicToolAdmission};
use trogonai_harness_tooling::registry::Registry;
use trogonai_harness_types::ToolName;

/// Whether `name` is an advertised MCP tool the runtime still holds.
///
/// `admission` is [`None`] on a host with no MCP runtime to ask, which is not
/// the same as a runtime that answered no, but has the same consequence: the runtime
/// will not describe a tool it cannot confirm.
#[must_use]
pub async fn dynamic_mcp_tool_available(
    registry: &Registry,
    name: &ToolName,
    advertised: &[ToolName],
    admission: Option<&dyn DynamicToolAdmission>,
    access: Access<'_>,
) -> bool {
    if !registry.names_dynamic_mcp_tool(name, advertised) {
        return false;
    }
    match admission {
        Some(runtime) => runtime.has(name.as_str(), access).await,
        None => false,
    }
}

#[cfg(test)]
mod tests;
