//! What a turn's MCP call needs from its session, beyond
//! [`trogonai_harness_mcp::server_runtime::runtime::McpRuntime`].

use std::time::Duration;

use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::features::tools::Limits;

/// What a turn's MCP call needs from the session that
/// [`trogonai_harness_mcp::server_runtime::runtime::McpRuntime`] does not carry.
///
/// Built once, when a session opens, from the same values the host's
/// discovery pass uses, and shared with every turn over that session rather
/// than rebuilt per call.
#[derive(Debug)]
pub struct McpSessionSeams {
    /// Renews the credentials a remote server is reached under.
    pub authorizer: Authorizer,
    /// Where those credentials are kept between connections.
    pub credentials: CredentialStore,
    /// How long a connection may wait on a credential.
    pub credential_budget: Duration,
    /// What a catalog may be made of.
    pub limits: Limits,
    /// The version the runtime names itself by in every handshake.
    pub app_version: String,
}
