//! Reading every configured server at one instant, for the two audiences that
//! ask.
//!
//! A person asks what is working and what to do about what is not; a model asks
//! which servers it may call and how many tools each has. Both answers come off
//! the same reading, taken once so the two cannot disagree, and both are held
//! to the same rule about discovery: a server whose catalogs have not been
//! published yet is reported on what the profile says rather than on catalogs
//! that are half fetched.
//!
//! Whether a subscription has seen a change nothing has acted on is read off
//! the subscription rather than off the server, because a subscription belongs
//! to whoever is reading the transport's frames.
//!
//! Which tools the permission rules refuse everywhere is asked through
//! [`RevokedTools`], because those rules live above this crate. The clock is
//! likewise handed in: the instant a snapshot is captured at is the caller's to
//! choose, not this module's to read.

use crate::health::{ConnectionState, ServerSnapshot, Snapshot};
use crate::model_catalog;
use crate::server_runtime::access_view::RevokedTools;
use crate::server_runtime::catalog::{DiscoveryState, ServerState};
use crate::server_runtime::catalog_identity::server_catalog_available;
use crate::server_runtime::catalog_refresh::WatchedServer;
use crate::server_runtime::server::McpServer;
use crate::server_runtime::server_health::CatalogMetadata;
use crate::server_runtime::server_snapshot::{
    CatalogCount, ServerCatalogFacts, ServerConfigFacts, ServerConnectionFacts, ServerHealthFacts, ServerIdentityFacts,
    server_model_summary, snapshot_before_discovery_publication,
};
use crate::{contract::McpTransport, health};

/// How far both of the runtime's discovery passes have got.
///
/// The two are asked about together because a model summary needs both: the
/// first says whether the catalogs can be believed, and the second says whether
/// a server that is not connected might still come up if it were asked for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DiscoveryProgress {
    /// How far the startup pass has got.
    pub discovery: DiscoveryState,
    /// How far the pass over the servers held back until they are wanted has
    /// got.
    pub deferred: DiscoveryState,
}

/// The connection state the runtime last published for a server.
const fn published_connection(state: ServerState) -> ConnectionState {
    match state {
        ServerState::Disconnected => ConnectionState::Disconnected,
        ServerState::Disabled => ConnectionState::Disabled,
        ServerState::Ready => ConnectionState::Ready,
        ServerState::Failed => ConnectionState::Failed,
    }
}

/// Whether the transport process is still alive, for the transport that has
/// one.
///
/// Only a child process can be looked at this way. A remote endpoint has
/// nothing running locally to ask about, so the answer is absent rather than
/// false: absent means unknowable, and false would read as dead.
fn transport_running(server: &McpServer) -> Option<bool> {
    match server.config.transport {
        McpTransport::Stdio => Some(
            server
                .connection
                .transport
                .stdio()
                .is_some_and(crate::stdio_dispatcher::Dispatcher::is_running),
        ),
        McpTransport::Http | McpTransport::Sse => None,
    }
}

/// What the profile says about one server.
#[must_use]
pub fn server_config_facts(server: &McpServer) -> ServerConfigFacts {
    ServerConfigFacts {
        source: server.config.source,
        scope: server.config.scope,
        required: server.config.required,
        enabled: server.config.enabled,
        transport: server.config.transport,
        workspace_admission: server.config.workspace_admission,
        authentication_configured: server.config.auth.is_some()
            || server.config.bearer_token_env.is_some()
            || !server.config.header_env.is_empty(),
        workload_grant: server.config.uses_workload_grant(),
    }
}

/// Everything one server's rows are written from.
///
/// `invalidated` is what the subscription reading this server's frames last
/// saw, because the subscription is not the server's to hold.
#[must_use]
pub fn server_health_facts(server: &McpServer, invalidated: bool) -> ServerHealthFacts<'_> {
    let connection = &server.connection;
    let features = &connection.features;
    ServerHealthFacts {
        identity: ServerIdentityFacts {
            configured_name: &server.config.name,
            negotiated_name: connection.negotiated_server_name.as_deref(),
            negotiated_version: connection.negotiated_server_version.as_deref(),
            negotiated_protocol_version: &connection.negotiated_protocol_version,
        },
        config: server_config_facts(server),
        connection: ServerConnectionFacts {
            published: published_connection(server.state),
            transport_running: transport_running(server),
            credentials_present: server.has_credentials(),
            challenge_present: server.has_challenge(),
        },
        catalogs: ServerCatalogFacts {
            tools: CatalogCount {
                advertised: true,
                available: server_catalog_available(server),
                count: connection.tool_catalog.tools.len(),
            },
            resources: CatalogCount {
                advertised: connection.capabilities.resources,
                available: features.resources.available,
                count: features
                    .resources
                    .catalog
                    .as_ref()
                    .map_or(0, |catalog| catalog.items.len()),
            },
            resource_templates: CatalogCount {
                advertised: connection.capabilities.resources,
                available: features.resource_templates.available,
                count: features
                    .resource_templates
                    .catalog
                    .as_ref()
                    .map_or(0, |catalog| catalog.items.len()),
            },
            prompts: CatalogCount {
                advertised: connection.capabilities.prompts,
                available: features.prompts.available,
                count: features
                    .prompts
                    .catalog
                    .as_ref()
                    .map_or(0, |catalog| catalog.prompts.len()),
            },
            metadata: CatalogMetadata {
                tools: connection.tool_catalog.metadata,
                resources: features.resources.metadata,
                resource_templates: features.resource_templates.metadata,
                prompts: features.prompts.metadata,
            },
            generation: server.catalog_generation,
            restart_attempts: server.restart_attempts,
            last_successful_discovery_ms: connection.last_successful_discovery_ms,
            subscription: connection.subscription,
            invalidated,
        },
    }
}

/// Whether the subscription watching a server has seen a change nothing has
/// acted on.
fn watched_invalidated(watched: &WatchedServer<'_>) -> bool {
    watched
        .subscription
        .as_ref()
        .is_some_and(|subscription| subscription.has_invalidation())
}

/// One row per configured server, as of `captured_at_ms`.
///
/// While discovery is still running the rows say only what the profile says,
/// because a catalog half fetched is not a catalog anybody should be told
/// about.
#[must_use]
pub fn snapshot_health(
    watched: &[WatchedServer<'_>],
    discovery: DiscoveryState,
    runtime_generation: u64,
    captured_at_ms: u64,
) -> Snapshot {
    let servers: Vec<ServerSnapshot> = watched
        .iter()
        .map(|entry| {
            let server = &entry.server;
            if matches!(discovery, DiscoveryState::Complete) {
                server_health_facts(server, watched_invalidated(entry)).snapshot(runtime_generation, captured_at_ms)
            } else {
                snapshot_before_discovery_publication(
                    &server.config.name,
                    server_config_facts(server),
                    runtime_generation,
                    matches!(discovery, DiscoveryState::Loading),
                )
            }
        })
        .collect();
    Snapshot {
        captured_at_ms,
        servers,
        configuration_issues: Vec::new(),
    }
}

/// Every server as the model is told about it.
///
/// `include_ask_deferred` is whether a server held back until it is asked for
/// should be offered to the model as available on demand rather than reported
/// as unavailable. It only means anything while the deferred pass is still
/// outstanding: once that pass has finished, nothing is being held back.
#[must_use]
pub fn snapshot_model_catalog(
    watched: &[WatchedServer<'_>],
    progress: DiscoveryProgress,
    include_ask_deferred: bool,
    revoked: &dyn RevokedTools,
) -> model_catalog::Snapshot {
    let deferred_pending = include_ask_deferred && !matches!(progress.deferred, DiscoveryState::Complete);
    let servers = watched
        .iter()
        .map(|entry| {
            let server = &entry.server;
            if matches!(progress.discovery, DiscoveryState::Complete) {
                let facts = server_health_facts(server, watched_invalidated(entry));
                let names: Vec<String> = server
                    .connection
                    .tool_catalog
                    .tools
                    .iter()
                    .map(|tool| tool.prefixed_name.clone())
                    .collect();
                server_model_summary(&server.config.name, &facts, deferred_pending, &names, |name| {
                    !revoked.revoked(name)
                })
            } else {
                let config = server_config_facts(server);
                let connection = if config.enabled {
                    if matches!(progress.discovery, DiscoveryState::Loading) {
                        ConnectionState::Connecting
                    } else {
                        ConnectionState::Disconnected
                    }
                } else {
                    ConnectionState::Disabled
                };
                model_catalog::ServerSummary {
                    name: server.config.name.clone(),
                    availability: model_catalog::classify_availability(
                        connection,
                        config.configured_authentication_state(),
                        false,
                    ),
                    tool_count: None,
                }
            }
        })
        .collect();
    model_catalog::Snapshot { servers }
}

/// The servers and their tools, written out for a person to read.
#[must_use]
pub fn list_servers_and_tools(
    watched: &[WatchedServer<'_>],
    discovery: DiscoveryState,
    runtime_generation: u64,
    captured_at_ms: u64,
) -> String {
    health::render(&snapshot_health(watched, discovery, runtime_generation, captured_at_ms))
}

#[cfg(test)]
mod tests;
