//! Which catalog publication one model step was offered.
//!
//! A binding names the runtime, connection, catalog and authority generations
//! that were live when a tool was advertised, plus a digest of the definition
//! itself. Comparing bindings tells a caller whether the advertisement it holds
//! is still the one being served.

use trogonai_harness_types::McpToolBinding;

use crate::server_runtime::catalog::McpTool;
use crate::server_runtime::digest::digest_tool_binding_definition;
use crate::server_runtime::server::McpServer;

/// The binding a snapshot or schema request should be checked against.
#[must_use]
pub fn binding_for_snapshot(runtime_generation: u64, server: &McpServer, tool: &McpTool) -> McpToolBinding {
    McpToolBinding {
        runtime_generation,
        connection_generation: server.connection_generation,
        catalog_generation: server.catalog_generation,
        auth_generation: server.auth_generation,
        authority_id: server.authority.id(),
        definition_digest: digest_tool_binding_definition(tool, server.connection.instructions.as_deref()),
    }
}

#[cfg(test)]
mod tests;
