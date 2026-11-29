//! The set of servers a runtime holds, taken as a whole.
//!
//! Two things are done to the set rather than to any one server in it: a
//! server joins it, and every connection in it is taken down. Both are written
//! here so the runtime that owns the set is not the only thing that can do
//! them.
//!
//! A server joins only if the surface that configured it is allowed to set the
//! scope it asked for. That is checked before the server is added rather than
//! when it is reached, because a configuration nobody may have written is not
//! one to keep around and refuse later.

use crate::contract::{source_allows_scope, source_allows_workspace_admission};
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::McpServer;
use crate::streamable_http::PostSeams;

/// The surface that configured a server may not give it the scope it asked
/// for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the configuration source may not set that scope")]
pub struct ConfigScopeMismatchError;

/// The admission field does not match the configuration source.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("workspace admission is only meaningful for workspace-scoped servers")]
pub struct ConfigAdmissionMismatchError;

/// Why a configured server could not join the roster.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum AddServerError {
    /// The scope and source disagree.
    #[error(transparent)]
    Scope(#[from] ConfigScopeMismatchError),
    /// The admission field and source disagree.
    #[error(transparent)]
    Admission(#[from] ConfigAdmissionMismatchError),
}

/// Adds a configured server to the set.
///
/// # Errors
///
/// [`AddServerError`] when the configuration is inconsistent. Nothing is added
/// in that case.
pub fn add_server(servers: &mut Vec<McpServer>, config: McpServerConfig) -> Result<(), AddServerError> {
    if !source_allows_scope(config.source, config.scope) {
        return Err(ConfigScopeMismatchError.into());
    }
    if !source_allows_workspace_admission(config.source, config.workspace_admission) {
        return Err(ConfigAdmissionMismatchError.into());
    }
    servers.push(McpServer::configured(config));
    Ok(())
}

/// Turns configured servers into the set a runtime holds.
///
/// A profile that names no servers has nothing to run, which is why the answer
/// is optional: the caller has no runtime to start rather than an empty one.
///
/// # Errors
///
/// [`ConfigScopeMismatchError`] when a configuration asks for a scope the surface
/// that wrote it may not set. Nothing is kept in that case.
pub fn servers_from_configs(configs: Vec<McpServerConfig>) -> Result<Option<Vec<McpServer>>, AddServerError> {
    if configs.is_empty() {
        return Ok(None);
    }
    let mut servers = Vec::with_capacity(configs.len());
    for config in configs {
        add_server(&mut servers, config)?;
    }
    Ok(Some(servers))
}

/// Takes down every connection in the set, letting each server finish.
pub async fn disconnect_all(servers: &mut [McpServer], seams: PostSeams<'_>) {
    for server in servers {
        server.disconnect(seams).await;
    }
}

#[cfg(test)]
mod tests;
