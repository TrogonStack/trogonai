use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Command, HttpTransport, NoEnvironment, SecretStore, Timer, Tracer};

use super::*;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::elicitation::Capabilities;
use crate::feature_cache::{CacheKey, Freshness};
use crate::features::tools;
use crate::runtime::Access;
use crate::server_runtime::McpTool;
use crate::server_runtime::catalog::{McpServerConfig, ToolCatalogSnapshot};
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::published_tools::NoReservedToolNames;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::stdio_dispatcher::Dispatcher;
use crate::streamable_http::PostSeams;
use crate::tool_subscription::ReaderFinish;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    attach: ScriptedChild,
    diagnostic: BareProtocolDiagnostic,
    tracer: Tracer,
    limits: tools::Limits,
}

impl Harness {
    fn new() -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new()),
            timer: FixedTimer::on(FixedClock::new()),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            attach: ScriptedChild::new(),
            diagnostic: BareProtocolDiagnostic,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
        }
    }

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Stdio,
            protocol: StdioProtocol::Modern,
            reserved: &self.reserved,
            tracer: &self.tracer,
        }
    }

    fn connect<'call>(
        &'call self,
        publication: &'call ToolPublication<'call>,
        lifecycle: &'call CredentialLifecycle<'call>,
    ) -> ServerConnect<'call> {
        ServerConnect {
            publication,
            attach: &self.attach,
            seams: PostSeams {
                http: self.transport.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            control: ConnectionControl::default(),
            lifecycle,
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 0,
                target: Target::ToolServer("docs"),
            },
            waiters: &self.waiters,
            environment: &NoEnvironment,
            app_version: "1.2.3",
            limits: &self.limits,
            elicitation: Capabilities::default(),
            diagnostic: &self.diagnostic,
        }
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

fn lifecycle<'call>(
    authorizer: &'call Authorizer,
    store: &'call CredentialStore,
    harness: &'call Harness,
) -> CredentialLifecycle<'call> {
    CredentialLifecycle {
        authorizer,
        store,
        waiters: &harness.waiters,
        cancel: &harness.cancel,
        budget: Duration::from_secs(5),
    }
}

fn child_server(child: &ScriptedChild) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    let dispatcher =
        block_on(Dispatcher::start(child, Command::new("server"), 1, 64 * 1024)).expect("the child was attached");
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
    server
}

fn public_key(server: &McpServer) -> CacheKey {
    tools_cache_key(server, CacheScope::Public, auth_identity_for_headers(&[]))
}

fn cached(server: &McpServer, freshness: Freshness) -> SnapshotMetadata {
    SnapshotMetadata {
        key: public_key(server),
        connection_generation: 3,
        catalog_generation: 7,
        fetched_at_ms: 0,
        expires_at_ms: 60_000,
        scope: CacheScope::Public,
        freshness,
        refresh_attempt: 0,
        retry_at_ms: 30_000,
        content_digest: [1; 32],
        subscription: None,
    }
}

fn tool(name: &str) -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: name.to_owned(),
        prefixed_name: format!("docs__{name}"),
        title: None,
        description: String::new(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: name.to_owned(),
        server_instructions: None,
    }
}

fn refresh(server: &mut McpServer, harness: &Harness) -> Result<bool, RefreshError> {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut held = None;
    let mut claimed = HashSet::new();
    block_on(refresh_tool_catalog(
        server,
        &mut held,
        &mut claimed,
        &mut HashMap::new(),
        connect,
        &NeverFinished,
    ))
}

#[test]
fn a_server_nothing_is_connected_to_is_not_asked_for_a_fresh_catalog() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.connection.tool_catalog.metadata = Some(cached(&server, Freshness::Stale));

    assert_eq!(refresh(&mut server, &harness).ok(), Some(true));
    assert_eq!(
        server
            .connection
            .tool_catalog
            .metadata
            .map(|metadata| metadata.freshness),
        Some(Freshness::Stale)
    );
}

#[test]
fn a_server_holding_no_catalog_has_nothing_to_bring_up_to_date() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.state = ServerState::Ready;

    assert_eq!(refresh(&mut server, &harness).ok(), Some(true));
    assert!(server.connection.tool_catalog.metadata.is_none());
}

#[test]
fn a_catalog_still_inside_its_lifetime_is_served_as_it_stands() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.state = ServerState::Ready;
    server.connection.tool_catalog.metadata = Some(cached(&server, Freshness::Fresh));

    assert_eq!(refresh(&mut server, &harness).ok(), Some(true));
    assert_eq!(
        server
            .connection
            .tool_catalog
            .metadata
            .map(|metadata| metadata.freshness),
        Some(Freshness::Fresh)
    );
}

#[test]
fn a_catalog_whose_last_refresh_failed_is_left_to_wait_out_its_backoff() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.state = ServerState::Ready;
    server.connection.tool_catalog.metadata = Some(cached(&server, Freshness::FailedRefresh));

    assert_eq!(refresh(&mut server, &harness).ok(), Some(true));
    assert_eq!(
        server
            .connection
            .tool_catalog
            .metadata
            .map(|metadata| metadata.freshness),
        Some(Freshness::FailedRefresh)
    );
}

fn commit(
    server: &mut McpServer,
    transition: ReplacementDecision,
    latest: SnapshotMetadata,
    source: SnapshotMetadata,
    replacement: ToolCatalogSnapshot,
) -> Result<bool, RefreshError> {
    let tracer = Tracer::disabled();
    commit_replacement(
        server,
        &mut None,
        CatalogCommit {
            transition,
            latest: &latest,
            source: &source,
            may_serve_snapshot: true,
            invalidation_generation: 0,
            now_ms: 1_000,
            tracer: &tracer,
        },
        replacement,
    )
}

fn replacement(server: &McpServer, tools: Vec<McpTool>) -> ToolCatalogSnapshot {
    let mut snapshot = ToolCatalogSnapshot {
        tools,
        ..ToolCatalogSnapshot::empty()
    };
    snapshot.metadata = Some(SnapshotMetadata {
        content_digest: digest_mcp_tools(&snapshot.tools),
        ..cached(server, Freshness::Fresh)
    });
    snapshot
}

#[test]
fn an_answer_about_a_connection_that_has_been_replaced_is_not_written_back() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.connection.tool_catalog.tools = vec![tool("search")];
    server.connection.tool_catalog.available = true;
    let latest = cached(&server, Freshness::Fresh);
    let stale = SnapshotMetadata {
        connection_generation: 2,
        ..latest
    };
    let replacement = replacement(&server, vec![tool("fetch")]);

    assert_eq!(
        commit(
            &mut server,
            ReplacementDecision::RejectStaleGeneration,
            latest,
            stale,
            replacement,
        )
        .ok(),
        Some(true)
    );
    assert_eq!(server.connection.tool_catalog.tools.len(), 1);
}

#[test]
fn an_answer_belonging_to_another_identity_is_recorded_as_a_failed_refresh() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.connection.tool_catalog.tools = vec![tool("search")];
    let latest = cached(&server, Freshness::Fresh);
    server.connection.tool_catalog.metadata = Some(latest);
    let replacement = replacement(&server, vec![tool("fetch")]);

    assert_eq!(
        commit(
            &mut server,
            ReplacementDecision::RejectCacheKey,
            latest,
            latest,
            replacement,
        )
        .ok(),
        Some(true)
    );
    assert_eq!(
        server
            .connection
            .tool_catalog
            .metadata
            .map(|metadata| metadata.freshness),
        Some(Freshness::FailedRefresh)
    );
    assert_eq!(server.connection.tool_catalog.tools.len(), 1);
}

#[test]
fn a_refresh_that_found_the_same_tools_moves_only_the_bookkeeping() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.connection.tool_catalog.tools = vec![tool("search")];
    server.catalog_generation = 7;
    let latest = cached(&server, Freshness::Fresh);
    server.connection.tool_catalog.metadata = Some(latest);
    let replacement = replacement(&server, vec![tool("fetch")]);

    assert_eq!(
        commit(
            &mut server,
            ReplacementDecision::MetadataOnly,
            latest,
            latest,
            replacement,
        )
        .ok(),
        Some(true)
    );
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.catalog_generation, 7);
    assert_eq!(server.connection.tool_catalog.tools.len(), 1);
    assert!(server.connection.tool_catalog.available);
}

#[test]
fn a_refresh_that_found_different_tools_replaces_the_whole_catalog() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.connection.tool_catalog.tools = vec![tool("search")];
    server.catalog_generation = 7;
    let latest = cached(&server, Freshness::Fresh);
    server.connection.tool_catalog.metadata = Some(latest);
    let replacement = replacement(&server, vec![tool("fetch"), tool("read")]);

    assert_eq!(
        commit(
            &mut server,
            ReplacementDecision::ReplaceSnapshot,
            latest,
            latest,
            replacement,
        )
        .ok(),
        Some(true)
    );
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.catalog_generation, 8);
    assert_eq!(
        server
            .connection
            .tool_catalog
            .metadata
            .map(|metadata| metadata.catalog_generation),
        Some(8)
    );
    assert_eq!(server.connection.tool_catalog.tools.len(), 2);
}

fn watched(server: McpServer) -> WatchedServer<'static> {
    WatchedServer {
        server,
        subscription: None,
    }
}

fn sweep(watched: &mut [WatchedServer<'static>], harness: &Harness) {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut claimed = HashSet::new();
    block_on(refresh_all_tool_catalogs(
        watched,
        &mut claimed,
        connect,
        &NeverFinished,
    ))
    .expect("the caller was admitted");
}

#[test]
fn a_sweep_leaves_every_catalog_that_is_still_current_as_it_stands() {
    let harness = Harness::new();
    let first = ScriptedChild::new();
    let second = ScriptedChild::new();
    let mut entries = Vec::new();
    for child in [&first, &second] {
        let mut server = child_server(child);
        server.state = ServerState::Ready;
        server.connection.tool_catalog.metadata = Some(cached(&server, Freshness::Fresh));
        entries.push(watched(server));
    }

    sweep(&mut entries, &harness);

    for entry in &entries {
        assert_eq!(
            entry
                .server
                .connection
                .tool_catalog
                .metadata
                .map(|metadata| metadata.freshness),
            Some(Freshness::Fresh)
        );
    }
}

#[test]
fn a_name_no_server_publishes_is_not_asked_about() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    server.state = ServerState::Ready;
    server.connection.tool_catalog.tools = vec![tool("search")];
    server.connection.tool_catalog.metadata = Some(cached(&server, Freshness::Stale));
    let mut entries = vec![watched(server)];

    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut claimed = HashSet::new();
    block_on(refresh_tool_catalog_for_name(
        &mut entries,
        "docs__missing",
        &mut claimed,
        &mut HashMap::new(),
        connect,
        &NeverFinished,
    ))
    .expect("nothing publishes that name");

    assert_eq!(
        entries[0]
            .server
            .connection
            .tool_catalog
            .metadata
            .map(|metadata| metadata.freshness),
        Some(Freshness::Stale)
    );
}

#[test]
fn a_catalog_refreshed_more_times_than_can_be_counted_gives_up() {
    let child = ScriptedChild::new();
    let mut server = child_server(&child);
    let latest = SnapshotMetadata {
        catalog_generation: u64::MAX,
        ..cached(&server, Freshness::Fresh)
    };
    server.connection.tool_catalog.metadata = Some(latest);
    let replacement = replacement(&server, vec![tool("fetch")]);

    assert!(matches!(
        commit(
            &mut server,
            ReplacementDecision::ReplaceSnapshot,
            latest,
            latest,
            replacement,
        ),
        Err(RefreshError::GenerationExhausted)
    ));
}
