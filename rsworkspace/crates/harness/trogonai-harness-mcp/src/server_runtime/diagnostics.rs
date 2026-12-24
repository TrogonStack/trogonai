//! What a person is told about the servers when something is wrong.
//!
//! Two questions are asked here, and they are asked of different things. What
//! a server is doing right now is asked of the servers themselves, because the
//! answer is a listing meant for somebody reading their own configuration.
//! Whether the runtime can start at all is asked of a health snapshot, because startup
//! is judged on the same view every other surface is shown.

use crate::health::{ServerSnapshot, ServerStatus, StartupDecision, startup_decision};
use crate::server_runtime::catalog::ServerState;
use crate::server_runtime::catalog_identity::server_catalog_available;
use crate::server_runtime::health_snapshot::server_health_facts;
use crate::server_runtime::server::McpServer;

mod constants;
use constants::{UNEXPLAINED, UNNAMED};

/// Discovery is running, so nothing read now would still be true.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("MCP discovery is in progress")]
pub struct DiscoveryInProgressError;

/// One server, as somebody reading their own configuration sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ServerDiagnostic {
    /// The name it is configured under.
    pub name: String,
    /// The program it runs, or nothing for a server reached over the network.
    pub command: String,
    /// Where it stands.
    pub state: ServerState,
    /// What it is, as every other surface reports it.
    pub status: ServerStatus,
    /// How many tools it is offering.
    pub tool_count: usize,
    /// What went wrong, when something did.
    pub last_error: Option<String>,
}

/// Describes every configured server as it stands.
///
/// A server whose catalog is out of reach is reported as offering no tools
/// rather than as offering the ones it last offered: the count is what could be
/// called right now, and nothing in a held catalog can be.
///
/// # Errors
///
/// [`DiscoveryInProgressError`] while discovery is running, because a listing taken
/// then describes a state that is being replaced as it is read.
pub fn server_diagnostics(
    servers: &[McpServer],
    discovering: bool,
) -> Result<Vec<ServerDiagnostic>, DiscoveryInProgressError> {
    if discovering {
        return Err(DiscoveryInProgressError);
    }
    Ok(servers
        .iter()
        .map(|server| ServerDiagnostic {
            name: server.config.name.clone(),
            command: server.config.command.clone().unwrap_or_default(),
            state: server.state,
            status: status_of(server),
            tool_count: if server_catalog_available(server) {
                server.connection.tool_catalog.tools.len()
            } else {
                0
            },
            last_error: server.connection.last_error.clone(),
        })
        .collect())
}

fn status_of(server: &McpServer) -> ServerStatus {
    let facts = server_health_facts(server, false);
    ServerStatus::classify(
        facts.connection.observed(),
        facts.connection.authentication_state(facts.config),
        false,
    )
}

/// Why the runtime cannot start, when a required server is what stops it.
///
/// The first required server that is not ready is the one named, because a
/// person fixing their configuration fixes one thing at a time and the rest of
/// the list is the same message repeated.
///
/// A blocked startup with no required server to name still says so: the
/// decision was reached on the same servers, and answering nothing would read
/// as nothing being wrong.
#[must_use]
pub fn required_startup_failure(servers: &[ServerSnapshot]) -> Option<String> {
    if startup_decision(servers) != StartupDecision::Blocked {
        return None;
    }
    for server in servers {
        if !server.required || server.status() == ServerStatus::Ready {
            continue;
        }
        return Some(format!(
            "Required MCP server '{}' is {}: {}",
            server.configured_name,
            server.status().label(),
            server.failure.as_deref().unwrap_or(UNEXPLAINED)
        ));
    }
    Some(UNNAMED.to_owned())
}

#[cfg(test)]
mod tests;
