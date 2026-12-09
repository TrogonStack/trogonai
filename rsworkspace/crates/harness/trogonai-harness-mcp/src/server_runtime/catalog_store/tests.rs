use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer};
use trogonai_harness_types::Credential;

use super::*;
use crate::access_policy::Target;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::credentials::Credentials;
use crate::runtime::Access;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::published_tools::NoReservedToolNames;
use crate::server_runtime::server::NoLegacyUrlWaiters;

const LISTING: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[
        {"name":"search","description":"find things","inputSchema":{"type":"object"}},
        {"name":"fetch","description":"get things","inputSchema":{"type":"object"}}
    ]}}"#;

fn server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        ..McpServerConfig::default()
    })
}

const ENDPOINT: &str = "https://mcp.example.com/mcp";

fn remote() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    })
}

fn credentials(token: &str) -> Credentials {
    Credentials {
        endpoint: ENDPOINT.to_owned(),
        resource: ENDPOINT.to_owned(),
        issuer: "https://auth.example.com".to_owned(),
        client_id: Some("client-123".to_owned()),
        client_secret: None,
        access_token: Credential::new(token).expect("a token"),
        refresh_token: None,
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms: 3_600_000,
        authorization_endpoint: Some("https://auth.example.com/authorize".to_owned()),
        token_endpoint: "https://auth.example.com/token".to_owned(),
        revocation_endpoint: None,
    }
}

fn authorizer(http: &Arc<ScriptedTransport>) -> Authorizer {
    let clock = FixedClock::new();
    Authorizer::new(
        Arc::clone(http) as Arc<dyn HttpTransport>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
        Arc::new(FixedEntropy::repeating([7])),
    )
}

fn credential_store(home: &Arc<MemoryPrivateDir>) -> CredentialStore {
    let clock = FixedClock::new();
    CredentialStore::new(
        PrivateStore::new(Arc::clone(home) as Arc<dyn PrivateDirHandle>),
        Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock)) as Arc<dyn Timer>,
    )
}

fn unrestricted() -> AuthEffectAccess<'static> {
    AuthEffectAccess {
        access: Access::Unrestricted,
        runtime_generation: 1,
        target: Target::ToolServer("docs"),
    }
}

fn publication<'call>(tracer: &'call Tracer, reserved: &'call NoReservedToolNames) -> ToolPublication<'call> {
    ToolPublication {
        server_name: "docs",
        server_instructions: None,
        transport: McpTransport::Stdio,
        protocol: StdioProtocol::Legacy,
        reserved,
        tracer,
    }
}

fn stored(server: &mut McpServer, tracer: &Tracer, reserved: &NoReservedToolNames) {
    let mut claimed = HashSet::new();
    parse_and_store_tools(
        server,
        &publication(tracer, reserved),
        LISTING,
        4_200,
        &mut claimed,
        [0_u8; 32],
    )
    .expect("a readable listing");
}

fn refreshed(server: &McpServer) -> SnapshotMetadata {
    server
        .connection
        .tool_catalog
        .metadata
        .expect("a stored catalog was stamped")
}

#[test]
fn a_refresh_that_failed_ages_the_catalog_it_was_a_refresh_of() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let source = refreshed(&server);
    assert!(record_tool_refresh_failure(
        &mut server,
        &source,
        true,
        9_000,
        "the server did not answer",
        &tracer,
    ));
    let aged = refreshed(&server);
    assert_eq!(aged.freshness, Freshness::FailedRefresh);
    assert_eq!(aged.refresh_attempt, source.refresh_attempt + 1);
    assert!(aged.retry_at_ms > 9_000);
}

#[test]
fn a_failed_refresh_leaves_the_tools_it_could_not_check() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let source = refreshed(&server);
    record_tool_refresh_failure(&mut server, &source, true, 9_000, "unreachable", &tracer);
    assert_eq!(server.connection.tool_catalog.tools.len(), 2);
    assert!(server.connection.tool_catalog.available);
}

#[test]
fn a_failure_that_cannot_keep_serving_takes_the_catalog_out_of_reach() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let source = refreshed(&server);
    assert!(record_tool_refresh_failure(
        &mut server,
        &source,
        false,
        9_000,
        "the credentials were withdrawn",
        &tracer,
    ));
    assert!(!server.connection.tool_catalog.available);
    assert_eq!(server.connection.tool_catalog.tools.len(), 2);
}

#[test]
fn a_failure_against_a_catalog_that_has_since_been_replaced_ages_nothing() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let source = SnapshotMetadata {
        connection_generation: refreshed(&server).connection_generation + 1,
        ..refreshed(&server)
    };
    assert!(!record_tool_refresh_failure(
        &mut server,
        &source,
        false,
        9_000,
        "unreachable",
        &tracer,
    ));
    assert_eq!(refreshed(&server).freshness, Freshness::Fresh);
}

#[test]
fn a_failure_against_a_catalog_generation_that_has_moved_on_ages_nothing() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let source = SnapshotMetadata {
        catalog_generation: refreshed(&server).catalog_generation + 1,
        ..refreshed(&server)
    };
    assert!(!record_tool_refresh_failure(
        &mut server,
        &source,
        false,
        9_000,
        "unreachable",
        &tracer,
    ));
    assert_eq!(refreshed(&server).freshness, Freshness::Fresh);
}

#[test]
fn a_failure_against_a_catalog_nothing_was_ever_learned_about_ages_nothing() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let source = refreshed(&server);
    server.connection.tool_catalog.metadata = None;
    assert!(!record_tool_refresh_failure(
        &mut server,
        &source,
        true,
        9_000,
        "unreachable",
        &tracer,
    ));
    assert!(server.connection.tool_catalog.metadata.is_none());
}

#[test]
fn a_published_subscription_is_one_a_reader_can_see() {
    let tracer = Tracer::disabled();
    let mut server = server();
    assert!(!server.connection.subscription.present);
    publish_subscription(
        &mut server,
        SubscriptionIdentity {
            request_id: 9,
            generation: 2,
        },
        &tracer,
    );
    assert!(server.connection.subscription.present);
}

#[test]
fn everything_the_connection_published_is_stamped_with_what_watches_it() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let identity = SubscriptionIdentity {
        request_id: 9,
        generation: 2,
    };
    publish_subscription(&mut server, identity, &tracer);
    assert_eq!(
        server
            .connection
            .tool_catalog
            .metadata
            .and_then(|metadata| metadata.subscription),
        Some(identity)
    );
}

#[test]
fn a_catalog_that_was_never_fetched_is_not_stamped() {
    let tracer = Tracer::disabled();
    let mut server = server();
    publish_subscription(
        &mut server,
        SubscriptionIdentity {
            request_id: 9,
            generation: 2,
        },
        &tracer,
    );
    assert!(server.connection.tool_catalog.metadata.is_none());
    assert!(server.connection.features.resources.metadata.is_none());
    assert!(server.connection.features.prompts.metadata.is_none());
}

#[test]
fn an_unfinished_handshake_lists_tools_the_legacy_way() {
    assert_eq!(feature_protocol(StdioProtocol::Unselected), tools::Protocol::Legacy);
    assert_eq!(feature_protocol(StdioProtocol::Modern), tools::Protocol::Modern);
}

#[test]
fn a_listing_becomes_a_catalog_the_server_is_holding() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    let mut claimed = HashSet::new();
    parse_and_store_tools(
        &mut server,
        &publication(&tracer, &reserved),
        LISTING,
        4_200,
        &mut claimed,
        [0_u8; 32],
    )
    .expect("a readable listing");

    let catalog = &server.connection.tool_catalog;
    assert_eq!(catalog.tools.len(), 2);
    let metadata = catalog.metadata.expect("a stored catalog is stamped");
    assert_eq!(metadata.fetched_at_ms, 4_200);
    assert_eq!(metadata.connection_generation, 1);
    assert_eq!(metadata.catalog_generation, 1);
    assert_eq!(server.connection_generation, 1);
    assert_eq!(server.catalog_generation, 1);
    assert_eq!(claimed.len(), 2);
}

#[test]
fn a_server_already_holding_a_catalog_is_not_given_another() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    let mut claimed = HashSet::new();
    let publication = publication(&tracer, &reserved);
    parse_and_store_tools(&mut server, &publication, LISTING, 4_200, &mut claimed, [0_u8; 32])
        .expect("a readable listing");
    let second = parse_and_store_tools(&mut server, &publication, LISTING, 4_300, &mut claimed, [0_u8; 32]);
    assert_eq!(second, Err(ParseAndStoreError::Store(StoreError::CatalogNotEmpty)));
}

#[test]
fn a_listing_that_cannot_be_read_is_why_the_server_failed() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    let mut claimed = HashSet::new();
    let failure = parse_and_store_tools(
        &mut server,
        &publication(&tracer, &reserved),
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":"none"}}"#,
        4_200,
        &mut claimed,
        [0_u8; 32],
    )
    .expect_err("an unreadable listing");
    assert!(matches!(failure, ParseAndStoreError::Listing(_)));
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some(tools::Error::InvalidListResult.to_string().as_str())
    );
    assert!(claimed.is_empty());
}

#[test]
fn a_private_catalog_is_partitioned_by_who_fetched_it_and_a_public_one_is_not() {
    let server = server();
    let private = tools_cache_key(&server, CacheScope::Private, [7_u8; 32]);
    let public = tools_cache_key(&server, CacheScope::Public, [7_u8; 32]);
    assert_eq!(private.private_auth_identity, Some([7_u8; 32]));
    assert_eq!(public.private_auth_identity, None);
    assert_eq!(private.capability, Capability::ToolsList);
}

#[test]
fn a_server_out_of_generations_leaves_the_names_it_was_given_alone() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    server.catalog_generation = u64::MAX;
    let mut claimed = HashSet::new();
    let failure = parse_and_store_tools(
        &mut server,
        &publication(&tracer, &reserved),
        LISTING,
        4_200,
        &mut claimed,
        [0_u8; 32],
    )
    .expect_err("a server that cannot count any higher");
    assert_eq!(failure, ParseAndStoreError::Store(StoreError::GenerationExhausted));
    assert!(claimed.is_empty());
    assert!(server.connection.tool_catalog.tools.is_empty());
}

#[test]
fn nothing_has_a_freshness_while_the_catalogs_are_still_being_filled_in() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);

    assert_eq!(
        server_tool_freshness(std::slice::from_ref(&server), "docs", true, false, 0),
        None
    );
}

#[test]
fn a_server_nobody_configured_has_no_freshness() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);

    assert_eq!(
        server_tool_freshness(std::slice::from_ref(&server), "notes", false, false, 0),
        None
    );
}

#[test]
fn a_server_that_never_published_a_catalog_has_no_freshness() {
    let server = server();

    assert_eq!(
        server_tool_freshness(std::slice::from_ref(&server), "docs", false, false, 0),
        None
    );
}

#[test]
fn a_catalog_inside_its_lifetime_is_fresh() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let expires_at_ms = refreshed(&server).expires_at_ms;

    assert_eq!(
        server_tool_freshness(std::slice::from_ref(&server), "docs", false, false, expires_at_ms - 1,),
        Some(Freshness::Fresh)
    );
}

#[test]
fn a_catalog_past_its_lifetime_is_stale() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);
    let expires_at_ms = refreshed(&server).expires_at_ms;

    assert_eq!(
        server_tool_freshness(std::slice::from_ref(&server), "docs", false, false, expires_at_ms,),
        Some(Freshness::Stale)
    );
}

#[test]
fn a_catalog_a_subscription_saw_a_change_to_is_stale_whatever_the_clock_says() {
    let tracer = Tracer::disabled();
    let reserved = NoReservedToolNames;
    let mut server = server();
    stored(&mut server, &tracer, &reserved);

    assert_eq!(
        server_tool_freshness(std::slice::from_ref(&server), "docs", false, true, 0),
        Some(Freshness::Stale)
    );
}

#[test]
fn a_private_catalog_is_partitioned_by_the_credential_the_request_would_carry() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let credential_store = credential_store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &credential_store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = remote();

    server.auth_credentials = Some(credentials("access-1"));
    let one = block_on(current_cache_key(
        &mut server,
        CacheScope::Private,
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("the headers resolve");

    server.auth_credentials = Some(credentials("access-2"));
    let other = block_on(current_cache_key(
        &mut server,
        CacheScope::Private,
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("the headers resolve");

    assert_ne!(one, other);
    assert!(http.sent().is_empty());
}

#[test]
fn a_public_catalog_is_the_same_catalog_whoever_asks() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let credential_store = credential_store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &credential_store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = remote();

    server.auth_credentials = Some(credentials("access-1"));
    let one = block_on(current_cache_key(
        &mut server,
        CacheScope::Public,
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("nothing has to be resolved for a public catalog");

    server.auth_credentials = Some(credentials("access-2"));
    let other = block_on(current_cache_key(
        &mut server,
        CacheScope::Public,
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("nothing has to be resolved for a public catalog");

    assert_eq!(one, other);
}

#[test]
fn every_caller_of_a_child_process_trogonai_started_is_the_same_caller() {
    let http = Arc::new(ScriptedTransport::new());
    let home = Arc::new(MemoryPrivateDir::new());
    let cancel = CancelToken::default();
    let authorizer = authorizer(&http);
    let credential_store = credential_store(&home);
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &credential_store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut server = server();

    let private = block_on(current_cache_key(
        &mut server,
        CacheScope::Private,
        &lifecycle,
        unrestricted(),
        &NoEnvironment,
        0,
    ))
    .expect("a pipe has no headers to resolve");

    assert_eq!(private.private_auth_identity, Some(auth_identity_for_headers(&[])));
}
