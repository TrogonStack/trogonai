use super::*;

use crate::feature_cache::{CacheScope, Freshness, SnapshotMetadata};
use crate::health::{AuthenticationState, CacheFreshness};
use crate::model_catalog::Availability;
use crate::server_runtime::access_view::{NothingRevoked, Revoking};
use crate::server_runtime::catalog::{McpServerConfig, McpTool};
use crate::server_runtime::catalog_store::tools_cache_key;
use crate::server_runtime::digest::auth_identity_for_headers;

fn tool(name: &str) -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: name.to_owned(),
        prefixed_name: format!("docs__{name}"),
        title: None,
        description: "reads a file".to_owned(),
        input_schema_json: "{\"type\":\"object\"}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: name.to_owned(),
        server_instructions: None,
    }
}

fn configured() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    })
}

fn fresh_metadata(server: &McpServer) -> SnapshotMetadata {
    SnapshotMetadata {
        key: tools_cache_key(server, CacheScope::Public, auth_identity_for_headers(&[])),
        connection_generation: 1,
        catalog_generation: 1,
        fetched_at_ms: 0,
        expires_at_ms: 60_000,
        scope: CacheScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [1; 32],
        subscription: None,
    }
}

fn ready(tools: Vec<McpTool>) -> WatchedServer<'static> {
    let mut server = configured();
    server.config.transport = McpTransport::Http;
    server.state = ServerState::Ready;
    server.catalog_generation = 4;
    server.connection.negotiated_server_name = Some("docs-server".to_owned());
    server.connection.negotiated_server_version = Some("2.1".to_owned());
    server.connection.negotiated_protocol_version = "2025-06-18".to_owned();
    server.connection.last_successful_discovery_ms = Some(500);
    server.connection.tool_catalog.tools = tools;
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.metadata = Some(fresh_metadata(&server));
    WatchedServer {
        server,
        subscription: None,
    }
}

#[test]
fn a_ready_server_is_reported_on_what_it_published() {
    let watched = [ready(vec![tool("read"), tool("write")])];
    let snapshot = snapshot_health(&watched, DiscoveryState::Complete, 9, 1_000);

    assert_eq!(snapshot.captured_at_ms, 1_000);
    let row = &snapshot.servers[0];
    assert_eq!(row.configured_name, "docs");
    assert_eq!(row.negotiated_name.as_deref(), Some("docs-server"));
    assert_eq!(row.negotiated_version.as_deref(), Some("2.1"));
    assert_eq!(row.protocol_version.as_deref(), Some("2025-06-18"));
    assert_eq!(row.connection, ConnectionState::Ready);
    assert_eq!(row.counts.tools, Some(2));
    assert_eq!(row.counts.resources, Some(0));
    assert_eq!(row.cache_freshness, CacheFreshness::Fresh);
    assert_eq!(row.runtime_generation, 9);
    assert_eq!(row.catalog_generation, 4);
    assert_eq!(row.last_successful_discovery_ms, Some(500));
    assert_eq!(row.failure, None);
}

#[test]
fn a_catalog_a_server_offers_but_nobody_has_fetched_is_counted_as_unknown() {
    let mut watched = ready(Vec::new());
    watched.server.connection.capabilities.resources = true;
    watched.server.connection.capabilities.prompts = true;
    watched.server.connection.features.prompts.available = true;
    let snapshot = snapshot_health(&[watched], DiscoveryState::Complete, 1, 0);

    let row = &snapshot.servers[0];
    assert_eq!(row.counts.resources, None);
    assert_eq!(row.counts.resource_templates, None);
    assert_eq!(row.counts.prompts, Some(0));
}

#[test]
fn a_server_discovery_has_not_finished_with_is_reported_on_the_profile_alone() {
    let watched = [ready(vec![tool("read")])];
    let snapshot = snapshot_health(&watched, DiscoveryState::Loading, 9, 1_000);

    let row = &snapshot.servers[0];
    assert_eq!(row.connection, ConnectionState::Connecting);
    assert_eq!(row.negotiated_name, None);
    assert_eq!(row.counts.tools, None);
    assert_eq!(row.catalog_generation, 0);
}

#[test]
fn a_server_nothing_is_connecting_to_is_reported_disconnected() {
    let watched = [ready(vec![tool("read")])];
    let snapshot = snapshot_health(&watched, DiscoveryState::Idle, 9, 1_000);

    assert_eq!(snapshot.servers[0].connection, ConnectionState::Disconnected);
}

#[test]
fn a_required_server_that_is_switched_off_says_what_would_fix_it() {
    let mut watched = ready(Vec::new());
    watched.server.config.required = true;
    watched.server.config.enabled = false;
    watched.server.state = ServerState::Disabled;
    let snapshot = snapshot_health(&[watched], DiscoveryState::Complete, 1, 0);

    assert_eq!(
        snapshot.servers[0].failure.as_deref(),
        Some("Enable this required server or mark it optional.")
    );
}

#[test]
fn credentials_the_profile_holds_are_reported_before_any_have_been_accepted() {
    let mut watched = ready(Vec::new());
    watched.server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let snapshot = snapshot_health(&[watched], DiscoveryState::Complete, 1, 0);

    assert_eq!(snapshot.servers[0].authentication, AuthenticationState::Configured);
}

#[test]
fn a_child_process_that_is_not_running_is_not_reported_ready() {
    let mut watched = ready(Vec::new());
    watched.server.config.transport = McpTransport::Stdio;
    let snapshot = snapshot_health(&[watched], DiscoveryState::Complete, 1, 0);

    assert_eq!(snapshot.servers[0].connection, ConnectionState::Failed);
}

#[test]
fn a_remote_server_is_judged_on_what_it_published_rather_than_on_a_process() {
    let mut watched = ready(Vec::new());
    watched.server.config.transport = McpTransport::Http;
    let snapshot = snapshot_health(&[watched], DiscoveryState::Complete, 1, 0);

    assert_eq!(snapshot.servers[0].connection, ConnectionState::Ready);
}

#[test]
fn the_model_is_told_only_about_tools_it_could_call() {
    let watched = [ready(vec![tool("read"), tool("write")])];
    let progress = DiscoveryProgress {
        discovery: DiscoveryState::Complete,
        deferred: DiscoveryState::Complete,
    };
    let snapshot = snapshot_model_catalog(&watched, progress, false, &Revoking("docs__write"));

    assert_eq!(snapshot.servers[0].name, "docs");
    assert_eq!(snapshot.servers[0].tool_count, Some(1));
}

#[test]
fn a_server_held_back_until_it_is_wanted_is_offered_on_demand() {
    let mut watched = ready(Vec::new());
    watched.server.state = ServerState::Disconnected;
    watched.server.config.transport = McpTransport::Http;
    let progress = DiscoveryProgress {
        discovery: DiscoveryState::Complete,
        deferred: DiscoveryState::Loading,
    };
    let snapshot = snapshot_model_catalog(&[watched], progress, true, &NothingRevoked);

    assert_eq!(snapshot.servers[0].availability, Availability::AvailableOnDemand);
    assert_eq!(snapshot.servers[0].tool_count, None);
}

#[test]
fn the_model_is_told_a_server_is_still_being_discovered() {
    let watched = [ready(vec![tool("read")])];
    let progress = DiscoveryProgress {
        discovery: DiscoveryState::Loading,
        deferred: DiscoveryState::Idle,
    };
    let snapshot = snapshot_model_catalog(&watched, progress, true, &NothingRevoked);

    assert_eq!(snapshot.servers[0].availability, Availability::Discovering);
    assert_eq!(snapshot.servers[0].tool_count, None);
}

#[test]
fn the_listing_names_every_server_and_what_it_is_doing() {
    let mut remote = ready(vec![tool("read")]);
    remote.server.config.transport = McpTransport::Http;
    let listing = list_servers_and_tools(&[remote], DiscoveryState::Complete, 1, 0);

    assert!(listing.starts_with("MCP health (1 server):"));
    assert!(listing.contains("docs"));
    assert!(listing.contains("state=ready"));
}

#[test]
fn nothing_configured_is_said_plainly() {
    let listing = list_servers_and_tools(&[], DiscoveryState::Complete, 1, 0);

    assert_eq!(listing, "No MCP servers configured.\n");
}
