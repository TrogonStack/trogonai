use futures_executor::block_on;
use trogonai_harness_host::Command;
use trogonai_harness_host::memory::ScriptedChild;

use super::*;
use crate::access_policy::{ServerIdentity, Target, ToolIdentity, View};
use crate::contract::{ConfigScope, ConfigSource, McpTransport};
use crate::feature_cache::{CacheKey, CacheScope as SnapshotScope, Capability, Freshness, SnapshotMetadata};
use crate::features::common::{CacheHints, CacheScope, ResourceContent, ResourceData};
use crate::features::resources;
use crate::protocol_negotiation::{MODERN_PROTOCOL_VERSION, Protocol as StdioProtocol};
use crate::runtime::{LiveViewProvider, ResolvedLiveView, RuntimeError, ScopedAccess};
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::resource_read_cache::PublishedResourceRead;
use crate::server_runtime::server::{McpServer, ServerTransport};
use crate::stdio_dispatcher::Dispatcher;
use crate::tool_subscription::ReaderFinish;

const URI: &str = "file:///notes.md";

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

fn view() -> View {
    View {
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
        runtime_generation: 1,
        features_visible: true,
        servers: vec![ServerIdentity {
            authority_id: 0,
            name: "docs".to_owned(),
            source: ConfigSource::Profile,
            scope: ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
        }],
        tools: vec![ToolIdentity {
            name: "docs__read".to_owned(),
            server_name: "docs".to_owned(),
        }],
    }
}

struct FixedView(ResolvedLiveView);

#[async_trait::async_trait(?Send)]
impl LiveViewProvider for FixedView {
    async fn resolve(&self) -> Result<ResolvedLiveView, RuntimeError> {
        Ok(self.0.clone())
    }
}

fn unrestricted() -> AuthEffectAccess<'static> {
    AuthEffectAccess {
        access: Access::Unrestricted,
        runtime_generation: 1,
        target: Target::FeatureServer("docs"),
    }
}

fn subscribing_server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.connection_generation = 7;
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.negotiated_protocol_version = MODERN_PROTOCOL_VERSION.to_owned();
    server.connection.capabilities.resources_subscribe = true;
    let child = ScriptedChild::new();
    let dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 64 * 1024)).expect("the scripted child starts");
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
    server
}

fn watched(server: McpServer) -> WatchedServer<'static> {
    WatchedServer {
        server,
        subscription: None,
    }
}

fn cache_key() -> CacheKey {
    CacheKey {
        server_identity: [1u8; 32],
        protocol_version: [2u8; 32],
        capability: Capability::ResourceRead,
        normalized_arguments: [3u8; 32],
        private_auth_identity: None,
    }
}

fn remember(server: &mut McpServer, uri: &str) {
    let result = resources::ReadResult {
        contents: vec![ResourceContent {
            uri: uri.to_owned(),
            mime_type: None,
            annotations_json: None,
            metadata_json: None,
            data: ResourceData::Text("hello".to_owned()),
        }],
        cache: CacheHints {
            ttl_ms: Some(500),
            scope: CacheScope::Public,
        },
        cache_eligible: true,
    };
    server
        .connection
        .resource_read_cache
        .publish(PublishedResourceRead {
            uri,
            result: &result,
            key: cache_key(),
            connection_generation: 7,
            received_at_ms: 10,
            expires_at_ms: 1_000,
            scope: SnapshotScope::Public,
            content_digest: [0u8; 32],
            auth_generation: 1,
        })
        .expect("the cache has generations left");
}

fn ensure(entry: &mut WatchedServer<'_>, uri: &str) -> Result<ResourceWatch, ResourceWatchError> {
    futures_executor::block_on(ensure_resource_update_subscription(
        entry,
        uri,
        unrestricted(),
        &NeverFinished,
        false,
        &Tracer::disabled(),
    ))
}

#[test]
fn the_first_read_of_a_resource_puts_it_under_watch() {
    let mut entry = watched(subscribing_server());

    assert_eq!(
        ensure(&mut entry, URI).expect("the server accepts subscriptions"),
        ResourceWatch::Watching
    );
    let subscription = entry.subscription.as_ref().expect("a subscription is held");
    assert_eq!(subscription.resource_subscriptions(), [URI.to_owned()]);
    assert!(entry.server.connection.subscription.present);
}

#[test]
fn widening_the_watch_keeps_the_resources_already_cached() {
    let mut server = subscribing_server();
    remember(&mut server, "file:///a.md");
    remember(&mut server, "file:///b.md");
    let mut entry = watched(server);

    ensure(&mut entry, URI).expect("the server accepts subscriptions");

    let subscription = entry.subscription.as_ref().expect("a subscription is held");
    assert_eq!(
        subscription.resource_subscriptions(),
        ["file:///a.md".to_owned(), "file:///b.md".to_owned(), URI.to_owned()]
    );
}

#[test]
fn the_handover_stops_vouching_for_anything_learned_before_it() {
    let mut server = subscribing_server();
    remember(&mut server, "file:///a.md");
    server.connection.tool_catalog.metadata = Some(SnapshotMetadata {
        key: cache_key(),
        connection_generation: 7,
        catalog_generation: 1,
        fetched_at_ms: 0,
        expires_at_ms: 5_000,
        scope: SnapshotScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0u8; 32],
        subscription: None,
    });
    let mut entry = watched(server);

    ensure(&mut entry, URI).expect("the server accepts subscriptions");

    assert!(entry.server.connection.resource_read_cache.is_empty());
    let metadata = entry
        .server
        .connection
        .tool_catalog
        .metadata
        .as_ref()
        .expect("the tool catalog snapshot is still there");
    assert_eq!(metadata.expires_at_ms, 0);
    assert!(metadata.subscription.is_some());
}

#[test]
fn a_resource_already_watched_is_left_alone() {
    let mut entry = watched(subscribing_server());
    ensure(&mut entry, URI).expect("the server accepts subscriptions");
    let identity = entry.subscription.as_ref().expect("a subscription is held").identity();

    assert_eq!(
        ensure(&mut entry, URI).expect("the server accepts subscriptions"),
        ResourceWatch::AlreadyWatched
    );
    assert_eq!(
        entry
            .subscription
            .as_ref()
            .expect("the subscription is still held")
            .identity(),
        identity
    );
}

#[test]
fn a_server_that_cannot_watch_resources_is_left_unwatched() {
    let mut server = subscribing_server();
    server.connection.capabilities.resources_subscribe = false;
    let mut entry = watched(server);

    let outcome = ensure(&mut entry, URI).expect("asking is not a failure");

    assert_eq!(outcome, ResourceWatch::Unsupported);
    assert!(entry.subscription.is_none());
}

#[test]
fn a_server_on_the_older_revision_is_left_unwatched() {
    let mut server = subscribing_server();
    server.stdio_protocol = StdioProtocol::Legacy;
    server.connection.negotiated_protocol_version = "2024-11-05".to_owned();
    let mut entry = watched(server);

    let outcome = ensure(&mut entry, URI).expect("asking is not a failure");

    assert_eq!(outcome, ResourceWatch::Unsupported);
}

#[test]
fn a_scoped_caller_may_not_change_what_a_server_is_watched_for() {
    let mut entry = watched(subscribing_server());
    let captured = view();
    let provider = FixedView(ResolvedLiveView {
        authority_generation: 5,
        view: view(),
        action_authority_generation: 0,
    });
    let access = AuthEffectAccess {
        access: Access::Scoped(ScopedAccess {
            captured: &captured,
            admission_authority_generation: 5,
            live: &provider,
            action_authority_generation: 0,
        }),
        runtime_generation: 1,
        target: Target::FeatureServer("docs"),
    };

    let outcome = futures_executor::block_on(ensure_resource_update_subscription(
        &mut entry,
        URI,
        access,
        &NeverFinished,
        false,
        &Tracer::disabled(),
    ))
    .expect("a scoped caller that can see the server is not refused");

    assert_eq!(outcome, ResourceWatch::NotThisCallers);
    assert!(entry.subscription.is_none());
}

#[test]
fn a_caller_with_no_authority_at_all_is_refused() {
    let mut entry = watched(subscribing_server());
    let access = AuthEffectAccess {
        access: Access::Disabled,
        runtime_generation: 1,
        target: Target::FeatureServer("docs"),
    };

    let refusal = futures_executor::block_on(ensure_resource_update_subscription(
        &mut entry,
        URI,
        access,
        &NeverFinished,
        false,
        &Tracer::disabled(),
    ))
    .expect_err("a disabled caller reaches nothing");

    assert!(matches!(refusal, ResourceWatchError::Access(AccessError::Denied)));
}
