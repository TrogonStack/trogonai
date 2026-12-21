//! Whether the catalog a call was planned against is still the catalog the
//! server is holding.
//!
//! A tool call is prepared from a snapshot of one catalog entry and made some
//! time later. In between, the server may have been reconnected, refetched, or
//! authenticated as somebody else. What is checked here is whether the entry
//! the call was planned against is still there and still belongs to the caller.
//!
//! Authentication is the part that cannot be checked by comparing the entry:
//! a catalog fetched under one identity and served to another would be a leak
//! rather than a stale read. A private catalog therefore carries the identity
//! generation it was fetched under, and a caller that is about to act on one
//! takes a witness first and checks it after.

use crate::feature_cache::{CacheScope, SnapshotMetadata};
use crate::runtime::InputIdentityWitness;
use crate::server_runtime::catalog::{McpTool, ServerState, ToolCallSnapshot};
use crate::server_runtime::server::McpServer;
use crate::stdio_dispatcher::Dispatcher;

/// The catalog a call was planned against is no longer the one being served.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the tool catalog changed while the call was being prepared")]
pub struct CatalogChangedError;

/// Which authenticated identity a server's catalog has to still belong to.
///
/// Here the server is borrowed for as long as the witness lives, which is what makes it
/// impossible to check a witness against a server that has since been replaced.
#[derive(Clone, Copy, Debug)]
pub struct CatalogAuthWitness<'call> {
    /// The server whose catalog is being watched.
    pub server: &'call McpServer,
    /// The identity generation its catalog was fetched under.
    pub generation: u64,
}

/// Whether a server is still offering the tool a snapshot was taken of.
///
/// Everything the call depends on is compared, not just the name: a tool that
/// was renamed onto the same name, or reshaped, is a different tool to call.
#[must_use]
pub fn server_has_snapshot_tool(server: &McpServer, snapshot: &ToolCallSnapshot) -> bool {
    server.connection.tool_catalog.tools.iter().any(|tool| {
        tool.server_name == snapshot.server_name
            && tool.original_name == snapshot.original_name
            && tool.prefixed_name == snapshot.prefixed_name
            && tool.input_schema_json == snapshot.input_schema_json
            && tool.output_schema_json == snapshot.output_schema_json
    })
}

/// Whether a server's catalog may be served to whoever is asking.
///
/// A catalog with no metadata was never cached, so there is no partition it
/// could belong to somebody else.
#[must_use]
pub fn server_catalog_available(server: &McpServer) -> bool {
    if !server.connection.tool_catalog.available {
        return false;
    }
    server
        .connection
        .tool_catalog
        .metadata
        .is_none_or(|metadata| catalog_auth_partition_matches(server, &metadata))
}

/// The configured server going by a name.
#[must_use]
pub fn find_server<'servers>(servers: &'servers [McpServer], name: &str) -> Option<&'servers McpServer> {
    servers.iter().find(|server| server.config.name == name)
}

/// Whether a cached catalog still belongs to the identity now authenticated.
#[must_use]
pub fn catalog_auth_partition_matches(server: &McpServer, metadata: &SnapshotMetadata) -> bool {
    metadata.scope == CacheScope::Public || server.connection.tool_catalog.auth_generation == server.auth_generation
}

/// The identity generation a private catalog has to still be on.
///
/// A public catalog has none, because there is nothing about it that could
/// stop belonging to the caller.
#[must_use]
pub fn catalog_auth_witness(server: &McpServer) -> Option<u64> {
    let metadata = server.connection.tool_catalog.metadata?;
    if metadata.scope == CacheScope::Public {
        return None;
    }
    Some(server.connection.tool_catalog.auth_generation)
}

/// Checks that a server is still authenticated as it was when the witness was
/// taken.
///
/// # Errors
///
/// [`CatalogChangedError`] when the server has been authenticated as somebody else
/// since.
pub const fn validate_catalog_auth_witness(
    server: &McpServer,
    witness: Option<u64>,
) -> Result<(), CatalogChangedError> {
    match witness {
        None => Ok(()),
        Some(generation) if server.auth_generation == generation => Ok(()),
        Some(_) => Err(CatalogChangedError),
    }
}

/// Checks every witness a call was planned under.
///
/// # Errors
///
/// [`CatalogChangedError`] as soon as one of them no longer holds.
pub fn validate_catalog_auth_witnesses(witnesses: &[CatalogAuthWitness<'_>]) -> Result<(), CatalogChangedError> {
    for witness in witnesses {
        validate_catalog_auth_witness(witness.server, Some(witness.generation))?;
    }
    Ok(())
}

/// Moves a snapshot forward onto the catalog the server is holding now, when
/// it is still the same entry.
///
/// Returns whether it was: a snapshot of an entry the server no longer offers
/// is left alone, because refreshing its generations would make a stale call
/// look current.
pub fn refresh_snapshot_generations_if_identity_matches(
    server: &McpServer,
    snapshot: &mut ToolCallSnapshot,
    stdio_generation: Option<u64>,
) -> bool {
    let Some(metadata) = server.connection.tool_catalog.metadata else {
        return false;
    };
    if !server_catalog_available(server)
        || metadata.key != snapshot.cache_key
        || !server_has_snapshot_tool(server, snapshot)
    {
        return false;
    }
    snapshot.connection_generation = server.connection_generation;
    snapshot.catalog_generation = server.catalog_generation;
    snapshot.stdio_generation = stdio_generation;
    true
}

/// Moves a snapshot forward after a call was recovered without ever having
/// been sent.
///
/// A call that never left is a call that can simply be made again, but only
/// against the connection recovery just put in place, and only while the entry
/// it names is still on offer. Reports whether the snapshot now names the
/// connection the server is holding.
///
/// Here the server is passed in and borrowed for the call, so there is no second server it
/// could turn out to be.
#[must_use]
pub fn refresh_snapshot_after_unsent_recovery(
    server: &McpServer,
    snapshot: &mut ToolCallSnapshot,
    generation: u64,
) -> bool {
    let Some(dispatcher) = server.connection.transport.stdio() else {
        return false;
    };
    if dispatcher.connection_generation() != generation {
        return false;
    }
    refresh_snapshot_generations_if_identity_matches(server, snapshot, Some(generation))
}

/// Whether the server is still serving the catalog a tool call was planned
/// against.
///
/// Here the server is passed in: a caller that has already found it should not be able to be
/// handed a different one, and a caller that found nothing has nothing to ask about.
///
/// The subscription is asked about rather than read, because a subscription
/// belongs to whoever is reading frames off the connection rather than to the
/// server. `subscription_invalidated` is what that reader last saw.
#[must_use]
pub fn server_serves_snapshot(server: &McpServer, snapshot: &ToolCallSnapshot, subscription_invalidated: bool) -> bool {
    let Some(metadata) = server.connection.tool_catalog.metadata else {
        return false;
    };
    if !server_catalog_available(server) || metadata.key != snapshot.cache_key {
        return false;
    }
    if server.connection_generation != snapshot.connection_generation
        || server.catalog_generation != snapshot.catalog_generation
    {
        return false;
    }
    !subscription_invalidated && server_has_snapshot_tool(server, snapshot)
}

/// Which connection a call was planned over, as far as staleness goes.
///
/// A child process has a connection of its own that is counted, so a call
/// planned before a restart has to be told apart from one planned after it. A
/// remote server has nothing of the kind: what stands for its connection is
/// already among the generations the snapshot carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapshotConnection {
    /// A child process's pipes.
    Stdio {
        /// What the reader is on now, or nothing when the pipes are gone.
        current: Option<u64>,
        /// What the call was planned on.
        planned: u64,
    },
    /// A remote server's connection.
    Remote,
}

/// Whether a call planned earlier is still a call against this server.
///
/// Here it is one function and the difference is which connection is named.
#[must_use]
pub fn snapshot_still_current(
    server: &McpServer,
    snapshot: &ToolCallSnapshot,
    subscription_invalidated: bool,
    connection: SnapshotConnection,
) -> bool {
    if let SnapshotConnection::Stdio { current, planned } = connection
        && (current != Some(planned) || snapshot.stdio_generation != Some(planned))
    {
        return false;
    }
    server_serves_snapshot(server, snapshot, subscription_invalidated)
}

/// The server has published no catalog a call could be planned against.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, thiserror::Error)]
#[error("the server has no tool catalog to call against")]
pub struct ToolCatalogUnavailableError;

impl ToolCallSnapshot {
    /// Writes down what a call to `tool` on `server` is being planned against.
    ///
    /// A catalog with no metadata was never fetched, so there is no partition
    /// the call would belong to and nothing later to compare against. That is a
    /// refusal rather than a snapshot with holes in it.
    ///
    /// # Errors
    ///
    /// Returns [`ToolCatalogUnavailableError`] when the server has published no
    /// catalog metadata.
    pub fn of(server: &McpServer, tool: &McpTool) -> Result<Self, ToolCatalogUnavailableError> {
        let metadata = server
            .connection
            .tool_catalog
            .metadata
            .ok_or(ToolCatalogUnavailableError)?;
        Ok(Self {
            server_name: server.config.name.clone(),
            original_name: tool.original_name.clone(),
            prefixed_name: tool.prefixed_name.clone(),
            input_schema_json: tool.input_schema_json.clone(),
            output_schema_json: tool.output_schema_json.clone(),
            cache_key: metadata.key,
            connection_generation: server.connection_generation,
            catalog_generation: server.catalog_generation,
            stdio_generation: server
                .connection
                .transport
                .stdio()
                .map(Dispatcher::connection_generation),
        })
    }
}

/// What the runtime is doing when a witness is asked of it.
///
/// Here they are handed in together, because none of them is ever wanted on its own and a
/// server that knows nothing about what owns it cannot be asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RuntimeIdentity {
    /// The generation the runtime is on, bumped whenever it is replaced.
    pub generation: u64,
    /// Whether discovery is still filling in the catalogs.
    pub discovering: bool,
    /// Whether the runtime is being given up.
    pub retiring: bool,
}

/// The generations a question put to a server would be issued against.
///
/// A witness is only worth taking while the answer could still be applied.
/// A runtime that is still discovering has servers whose catalogs are half
/// built, and a runtime that is being given up will not be there to apply
/// anything, so neither hands one out.
///
/// A server that is not ready is not one questions are put to either. What
/// comes back is every generation an answer would have to still match, so a
/// late answer can be recognized as belonging to a call that is gone.
#[must_use]
pub fn input_identity_witness(
    servers: &[McpServer],
    name: &str,
    runtime: RuntimeIdentity,
) -> Option<InputIdentityWitness> {
    if runtime.discovering || runtime.retiring {
        return None;
    }
    let server = find_server(servers, name)?;
    if server.state != ServerState::Ready {
        return None;
    }
    Some(InputIdentityWitness {
        runtime_generation: runtime.generation,
        connection_generation: server.connection_generation,
        client_generation: server
            .connection
            .transport
            .stdio()
            .map_or(server.connection_generation, Dispatcher::connection_generation),
        catalog_generation: server.catalog_generation,
        auth_generation: server.auth_generation,
    })
}

#[cfg(test)]
mod tests;
