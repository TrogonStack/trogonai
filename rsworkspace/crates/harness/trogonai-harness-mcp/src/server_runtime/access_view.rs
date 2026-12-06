//! What one caller may see of MCP, gathered from the servers as they stand.
//!
//! A view is what an authority is captured against: the servers a caller could
//! see, the tools they published, and the revisions that would make either of
//! those stale. It is taken once, at the moment a call is admitted, and checked
//! again later against a view taken then, so a call that was let through under
//! one picture of the world is not carried out under another.
//!
//! Only a server that is answering is in a view, and only a tool policy has not
//! revoked outright. A server that publishes nothing a caller may reach is left
//! out entirely rather than named with nothing under it, because naming it
//! would tell a subagent about a server it may not use.

use crate::access_policy::View;
use crate::server_runtime::catalog_snapshot::CatalogSnapshot;
use crate::server_runtime::server::McpServer;
#[cfg(test)]
pub(crate) use crate::server_runtime::view_subject::Revoking;
pub use crate::server_runtime::view_subject::{NothingRevoked, RevokedTools, Viewer};

/// Every tool name a caller may call right now.
///
/// Nothing is named while discovery is running: the catalogs are half built,
/// and a name missing from them does not mean it is not coming.
#[must_use]
pub fn snapshot_tool_names(servers: &[McpServer], revoked: &dyn RevokedTools, discovering: bool) -> Vec<String> {
    CatalogSnapshot::of_servers(servers, 0, discovering).tool_names(revoked)
}

/// The authority a caller holds over MCP, frozen as it stands.
#[must_use]
pub fn snapshot_access_view(
    servers: &[McpServer],
    viewer: Viewer<'_>,
    revoked: &dyn RevokedTools,
    runtime_generation: u64,
) -> View {
    CatalogSnapshot::of_servers(servers, runtime_generation, false).access_view(viewer, revoked)
}

#[cfg(test)]
mod tests;
