//! Starting the child process a stdio server runs as.
//!
//! The generation is spent before the process is started, so a server that
//! failed to start still moves on: nothing that arrives late from an earlier
//! run can ever be mistaken for an answer from this one.

use std::collections::BTreeMap;

use trogonai_harness_host::env::Environment;
use trogonai_harness_host::{Command, ProcessAttach};

use crate::server_runtime::limits::MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES;
use crate::server_runtime::server::{McpServer, ServerTransport};
use crate::stdio_dispatcher::Dispatcher;

mod constants;
use constants::INHERITED_NAMES;

/// Why a server's child process could not be started.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
pub enum SpawnError {
    /// The server has been started more times than a `u64` can count.
    #[error("the server has no generations left")]
    GenerationExhausted,
    /// The host would not start the command, or started it without the pipes
    /// this needs.
    #[error("the MCP server process was never started")]
    NotStarted,
}

/// Starts `command` as this server's connection.
///
/// The connection the server was holding is replaced, so a caller that had one
/// gives it up first.
///
/// The child gets [`INHERITED_NAMES`] from `environment` and then the
/// environment on the connection, which wins. Nothing else of the runtime's own
/// environment reaches it, so a server never sees the runtime's credentials.
///
/// # Errors
///
/// [`SpawnError`] when the server has run out of generations, or when the host
/// would not start the command.
pub async fn spawn_stdio_server(
    server: &mut McpServer,
    attach: &dyn ProcessAttach,
    environment: &dyn Environment,
    command: Command,
) -> Result<(), SpawnError> {
    let generation = server.next_generation;
    server.next_generation = generation.checked_add(1).ok_or(SpawnError::GenerationExhausted)?;

    let mut env = BTreeMap::new();
    for name in INHERITED_NAMES {
        if let Some(value) = environment.var(name) {
            // An exported shell function is not passed on.
            if !value.starts_with("()") {
                env.insert((*name).to_owned(), value);
            }
        }
    }
    for entry in &server.connection.env {
        env.insert(entry.key.clone(), entry.value.clone());
    }
    let command = command.with_only(env);

    let dispatcher = Dispatcher::start(attach, command, generation, MCP_DISCOVERY_RESPONSE_FRAME_CAP_BYTES)
        .await
        .map_err(|_| SpawnError::NotStarted)?;
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
    Ok(())
}

#[cfg(test)]
mod tests;
