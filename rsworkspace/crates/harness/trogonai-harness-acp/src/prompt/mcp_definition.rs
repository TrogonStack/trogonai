//! Whether a tool definition the caller already holds is still current.

use trogonai_harness_config::context_limits::{Name as LimitName, Resolved};
use trogonai_harness_mcp::runtime::{Access, DefinitionSnapshot};
use trogonai_harness_mcp::server_runtime::tool_queries::SchemaBounds;
use trogonai_harness_mcp::server_runtime::tool_rendering::ContextBound;
use trogonai_harness_types::{McpToolBinding, ToolCall};

use crate::prompt::context::AcpContext;
use crate::prompt::mcp_bridge::{WithoutMcp, mcp_snapshot_tool};

fn schema_bounds(resolved_instructions: Resolved, resolved_schema: Resolved) -> SchemaBounds<'static> {
    SchemaBounds {
        instructions: ContextBound {
            effective_bytes: resolved_instructions.effective_bytes(),
            source: resolved_instructions.source.label(),
        },
        schema: ContextBound {
            effective_bytes: resolved_schema.effective_bytes(),
            source: resolved_schema.source.label(),
        },
    }
}

impl<Transport> AcpContext<Transport> {
    /// Copies one published MCP tool definition when the caller's binding is stale.
    ///
    /// # Errors
    ///
    /// Returns [`WithoutMcp::Query`] when building the answer failed.
    pub async fn snapshot_mcp_definition(
        &self,
        call: &ToolCall,
        known: McpToolBinding,
        access: Access<'_>,
    ) -> Result<DefinitionSnapshot, WithoutMcp<trogonai_harness_mcp::server_runtime::tool_queries::QueryError>> {
        let limits = self.handles().context_limits;
        let bounds = schema_bounds(
            limits.get(LimitName::McpServerInstructionsBytes),
            limits.get(LimitName::McpSelectedSchemaBytes),
        );
        mcp_snapshot_tool(self, call.name.as_str(), known, bounds, access).await
    }
}
