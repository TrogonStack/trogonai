use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer};

use super::*;
use crate::access_policy::Target;
use crate::authorization::Authorizer;
use crate::credential_store::CredentialStore;
use crate::feature_cache::{Freshness, SnapshotMetadata};
use crate::features::common::CacheHints;
use crate::features::resources;
use crate::runtime::Access;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::tool_subscription::{SubscriptionState, Transport};

const URI: &str = "file:///notes.md";

struct Fixture {
    _http: Arc<ScriptedTransport>,
    cancel: CancelToken,
    authorizer: Authorizer,
    store: CredentialStore,
    waiters: NoLegacyUrlWaiters,
}

impl Fixture {
    fn new() -> Self {
        let http = Arc::new(ScriptedTransport::new());
        let home = MemoryPrivateDir::new();
        let clock = FixedClock::new();
        let authorizer = Authorizer::new(
            Arc::clone(&http) as Arc<dyn HttpTransport>,
            Arc::new(clock.clone()) as Arc<dyn Clock>,
            Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
            Arc::new(FixedEntropy::repeating([7])),
        );
        let store = CredentialStore::new(
            PrivateStore::new(home as Arc<dyn PrivateDirHandle>),
            Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
            Arc::new(clock.clone()) as Arc<dyn Clock>,
            Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
        );
        Self {
            _http: http,
            cancel: CancelToken::default(),
            authorizer,
            store,
            waiters: NoLegacyUrlWaiters,
        }
    }

    fn lifecycle(&self) -> CredentialLifecycle<'_> {
        CredentialLifecycle {
            authorizer: &self.authorizer,
            store: &self.store,
            waiters: &self.waiters,
            cancel: &self.cancel,
            budget: Duration::from_secs(5),
        }
    }
}

fn unrestricted() -> AuthEffectAccess<'static> {
    AuthEffectAccess {
        access: Access::Unrestricted,
        runtime_generation: 1,
        target: Target::FeatureServer("docs"),
    }
}

fn catalog_metadata() -> SnapshotMetadata {
    SnapshotMetadata {
        key: read_cache_key(
            &listed_server(),
            "",
            CacheScope::Public,
            crate::server_runtime::digest::auth_identity_for_headers(&[]),
        ),
        connection_generation: 6,
        catalog_generation: 9,
        fetched_at_ms: 10,
        expires_at_ms: 1_000,
        scope: CacheScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 0,
        content_digest: [0u8; 32],
        subscription: None,
    }
}

fn bare_server() -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    });
    server.connection_generation = 6;
    server.auth_generation = 2;
    server
}

fn listed_server() -> McpServer {
    let mut server = bare_server();
    server.connection.features.resources.catalog = Some(resources::ResourceCatalog {
        items: vec![resources::Descriptor {
            uri: URI.to_owned(),
            name: "notes".to_owned(),
            ..resources::Descriptor::default()
        }],
        fetched_at_ms: 1,
        expires_at_ms: 2,
        cache_scope: FeatureCacheScope::Public,
    });
    server.connection.features.resources.available = true;
    server.connection.features.resources.auth_generation = 2;
    server
}

fn server_with_catalog() -> McpServer {
    let mut server = listed_server();
    server.connection.features.resources.metadata = Some(catalog_metadata());
    server
}

fn watched(server: McpServer) -> WatchedServer<'static> {
    WatchedServer {
        server,
        subscription: None,
    }
}

fn snapshot_of(server: &McpServer) -> FeatureIdentitySnapshot {
    server
        .connection
        .features
        .concrete_resource_identity(
            CatalogIdentity {
                server_name: server.config.name.as_str(),
                connection_generation: server.connection_generation,
                auth_generation: server.auth_generation,
            },
            URI,
        )
        .expect("the catalog is readable")
        .expect("the uri is listed")
}

fn answered(auth_identity: Option<[u8; 32]>) -> FetchedResourceRead {
    FetchedResourceRead {
        result: resources::ReadResult {
            contents: vec![resources::ResourceContent {
                uri: URI.to_owned(),
                mime_type: None,
                annotations_json: None,
                metadata_json: None,
                data: resources::ResourceData::Text("hello".to_owned()),
            }],
            cache: CacheHints {
                ttl_ms: Some(500),
                scope: FeatureCacheScope::Public,
            },
            cache_eligible: true,
        },
        auth_identity,
        received_at_ms: 100,
    }
}

fn publish(
    entry: &mut WatchedServer<'_>,
    snapshot: &FeatureIdentitySnapshot,
    fetched: &FetchedResourceRead,
) -> ResourceReadPublished {
    let fixture = Fixture::new();
    let lifecycle = fixture.lifecycle();
    block_on(publish_resource_read_cache(
        entry,
        ResourceReadPublication {
            snapshot,
            uri: URI,
            fetched,
        },
        CacheSettlement {
            lifecycle: &lifecycle,
            access: unrestricted(),
            environment: &NoEnvironment,
            now_ms: 0,
        },
    ))
    .expect("nothing had to be resolved")
}

#[test]
fn a_read_the_server_just_answered_is_remembered() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let fetched = answered(None);

    assert_eq!(publish(&mut entry, &snapshot, &fetched), ResourceReadPublished::Stored);
    let cached = entry.server.connection.resource_read_cache.entries();
    assert_eq!(cached.len(), 1);
    assert_eq!(cached[0].uri, URI);
    assert_eq!(cached[0].metadata.expires_at_ms, 600);
    assert_eq!(cached[0].metadata.connection_generation, 6);
    assert_eq!(cached[0].auth_generation, 2);
}

#[test]
fn a_read_answered_over_a_connection_that_has_since_been_replaced_is_thrown_away() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    entry.server.connection_generation = 7;
    let fetched = answered(None);

    assert_eq!(
        publish(&mut entry, &snapshot, &fetched),
        ResourceReadPublished::Discarded
    );
    assert!(entry.server.connection.resource_read_cache.is_empty());
}

#[test]
fn a_read_the_server_answered_for_somebody_else_is_thrown_away() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let mut fetched = answered(Some([9u8; 32]));
    fetched.result.cache.scope = FeatureCacheScope::Private;

    assert_eq!(
        publish(&mut entry, &snapshot, &fetched),
        ResourceReadPublished::Discarded
    );
    assert!(entry.server.connection.resource_read_cache.is_empty());
}

#[test]
fn a_read_anybody_may_see_is_kept_whoever_it_was_answered_for() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let fetched = answered(Some([9u8; 32]));

    assert_eq!(publish(&mut entry, &snapshot, &fetched), ResourceReadPublished::Stored);
    assert_eq!(
        entry.server.connection.resource_read_cache.entries()[0]
            .metadata
            .key
            .private_auth_identity,
        None
    );
}

#[test]
fn a_read_pinned_to_a_listing_the_server_has_stopped_offering_is_thrown_away() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    entry.server.connection.features.resources.available = false;
    let fetched = answered(None);

    assert_eq!(
        publish(&mut entry, &snapshot, &fetched),
        ResourceReadPublished::Discarded
    );
    assert!(entry.server.connection.resource_read_cache.is_empty());
}

#[test]
fn a_watcher_that_already_knows_the_listing_moved_takes_nothing() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let mut state = SubscriptionState::new(Transport::ModernStdio, 6, Vec::new());
    state.raise_resource_update();
    entry.subscription = Some(state);
    let fetched = answered(None);

    assert_eq!(
        publish(&mut entry, &snapshot, &fetched),
        ResourceReadPublished::Discarded
    );
    assert!(entry.server.connection.resource_read_cache.is_empty());
}

#[test]
fn a_watcher_with_nothing_outstanding_lets_the_read_through() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    entry.subscription = Some(SubscriptionState::new(Transport::ModernStdio, 6, Vec::new()));
    let fetched = answered(None);

    assert_eq!(publish(&mut entry, &snapshot, &fetched), ResourceReadPublished::Stored);
    assert_eq!(entry.server.connection.resource_read_cache.len(), 1);
}

#[test]
fn an_update_to_a_resource_empties_what_was_cached() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let fetched = answered(None);
    assert_eq!(publish(&mut entry, &snapshot, &fetched), ResourceReadPublished::Stored);
    let mut state = SubscriptionState::new(Transport::ModernStdio, 6, Vec::new());
    let raised = state.raise_resource_update();
    entry.subscription = Some(state);

    invalidate_resource_read_cache_if_needed(&mut entry, &Tracer::disabled());

    assert!(entry.server.connection.resource_read_cache.is_empty());
    let state = entry.subscription.as_ref().expect("the watcher is there");
    assert!(!state.has_resource_update());
    assert_eq!(state.resource_update_generation(), raised);
}

#[test]
fn a_server_nothing_is_watching_keeps_what_it_cached() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let fetched = answered(None);
    assert_eq!(publish(&mut entry, &snapshot, &fetched), ResourceReadPublished::Stored);

    invalidate_resource_read_cache_if_needed(&mut entry, &Tracer::disabled());

    assert_eq!(entry.server.connection.resource_read_cache.len(), 1);
}

#[test]
fn a_watcher_that_has_heard_nothing_leaves_the_cache_alone() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let fetched = answered(None);
    assert_eq!(publish(&mut entry, &snapshot, &fetched), ResourceReadPublished::Stored);
    entry.subscription = Some(SubscriptionState::new(Transport::ModernStdio, 6, Vec::new()));

    invalidate_resource_read_cache_if_needed(&mut entry, &Tracer::disabled());

    assert_eq!(entry.server.connection.resource_read_cache.len(), 1);
}

fn finish(
    entry: &mut WatchedServer<'_>,
    snapshot: &FeatureIdentitySnapshot,
    fetched: FetchedResourceRead,
    access: AuthEffectAccess<'_>,
) -> Result<ResourceReadResult, FinishResourceReadError> {
    let fixture = Fixture::new();
    let lifecycle = fixture.lifecycle();
    block_on(finish_fetched_resource_read(
        entry,
        URI,
        fetched,
        snapshot,
        CacheSettlement {
            lifecycle: &lifecycle,
            access,
            environment: &NoEnvironment,
            now_ms: 0,
        },
    ))
}

#[test]
fn a_read_worth_keeping_is_both_answered_and_remembered() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);

    let answer = finish(&mut entry, &snapshot, answered(None), unrestricted()).expect("the caller may read the server");

    assert_eq!(answer.server_name, "docs");
    assert_eq!(answer.uri, URI);
    assert_eq!(answer.contents.len(), 1);
    assert!(answer.untrusted);
    assert!(answer.protocol_diagnostic.is_none());
    assert_eq!(entry.server.connection.resource_read_cache.len(), 1);
}

#[test]
fn a_read_the_server_said_not_to_keep_is_answered_and_forgotten() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let mut fetched = answered(None);
    fetched.result.cache_eligible = false;

    let answer = finish(&mut entry, &snapshot, fetched, unrestricted()).expect("the read is answerable");

    assert_eq!(answer.contents.len(), 1);
    assert!(entry.server.connection.resource_read_cache.is_empty());
}

#[test]
fn a_read_nobody_stale_may_keep_is_still_answered() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    entry.server.connection_generation = 7;

    let answer = finish(&mut entry, &snapshot, answered(None), unrestricted()).expect("the read is answerable");

    assert_eq!(answer.contents.len(), 1);
    assert!(entry.server.connection.resource_read_cache.is_empty());
}

#[test]
fn a_caller_with_no_authority_is_refused_before_anything_is_kept() {
    let server = server_with_catalog();
    let snapshot = snapshot_of(&server);
    let mut entry = watched(server);
    let denied = AuthEffectAccess {
        access: Access::Disabled,
        runtime_generation: 1,
        target: Target::FeatureServer("docs"),
    };

    let refusal = finish(&mut entry, &snapshot, answered(None), denied).expect_err("a disabled caller reaches nothing");

    assert!(matches!(refusal, FinishResourceReadError::Access(AccessError::Denied)));
    assert!(entry.server.connection.resource_read_cache.is_empty());
}
