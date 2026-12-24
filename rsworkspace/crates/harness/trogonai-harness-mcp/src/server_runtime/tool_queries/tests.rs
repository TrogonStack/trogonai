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
use crate::auth_effects::AuthEffectAccess;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::elicitation::Capabilities;
use crate::feature_cache::{CacheScope, Freshness, SnapshotMetadata};
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::runtime::Access;
use crate::server_runtime::McpTool;
use crate::server_runtime::access_view::{NothingRevoked, Revoking};
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::catalog_store::tools_cache_key;
use crate::server_runtime::connect::BareProtocolDiagnostic;
use crate::server_runtime::credential_lifecycle::CredentialLifecycle;
use crate::server_runtime::digest::auth_identity_for_headers;
use crate::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use crate::server_runtime::server::{McpServer, NoLegacyUrlWaiters, ServerTransport};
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

fn fresh_metadata(server: &McpServer) -> SnapshotMetadata {
    SnapshotMetadata {
        key: tools_cache_key(server, CacheScope::Public, auth_identity_for_headers(&[])),
        connection_generation: 3,
        catalog_generation: 7,
        fetched_at_ms: 0,
        expires_at_ms: 60_000,
        scope: CacheScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 30_000,
        content_digest: [1; 32],
        subscription: None,
    }
}

fn tool(name: &str, description: &str) -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: name.to_owned(),
        prefixed_name: format!("docs__{name}"),
        title: None,
        description: description.to_owned(),
        input_schema_json:
            "{\"type\":\"object\",\"properties\":{\"path\":{\"type\":\"string\"}},\"required\":[\"path\"]}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: format!("{name} {description}"),
        server_instructions: None,
    }
}

fn publishing(child: &ScriptedChild, tools: Vec<McpTool>) -> WatchedServer<'static> {
    let mut server = child_server(child);
    server.state = ServerState::Ready;
    server.connection.tool_catalog.tools = tools;
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.metadata = Some(fresh_metadata(&server));
    WatchedServer {
        server,
        subscription: None,
    }
}

const fn bound(effective_bytes: usize) -> ContextBound<'static> {
    ContextBound {
        effective_bytes,
        source: "default",
    }
}

fn schema_bounds(instructions: usize, schema: usize) -> SchemaBounds<'static> {
    SchemaBounds {
        instructions: bound(instructions),
        schema: bound(schema),
    }
}

fn search_bounds(description: usize, result: usize) -> SearchBounds<'static> {
    SearchBounds {
        description: bound(description),
        result: bound(result),
    }
}

fn ask_for_schema(
    watched: &mut [WatchedServer<'static>],
    name: &str,
    bounds: SchemaBounds<'_>,
    harness: &Harness,
    discovering: bool,
) -> Result<Option<ToolSchemaResult>, QueryError> {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut claimed = HashSet::new();
    block_on(tool_schema_json_by_name(
        watched,
        name,
        bounds,
        ToolQuery {
            guidance: GuidancePolicy::default(),
            claimed: &mut claimed,
            connect,
            reader: &NeverFinished,
            revoked: &NothingRevoked,
            discovering,
        },
    ))
}

fn ask_for_search(
    watched: &mut [WatchedServer<'static>],
    search: SearchRequest<'_>,
    bounds: SearchBounds<'_>,
    harness: &Harness,
    discovering: bool,
) -> SearchResult {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut claimed = HashSet::new();
    block_on(search_tools(
        watched,
        search,
        bounds,
        ToolQuery {
            guidance: GuidancePolicy::default(),
            claimed: &mut claimed,
            connect,
            reader: &NeverFinished,
            revoked: &NothingRevoked,
            discovering,
        },
    ))
    .expect("the caller was admitted")
}

fn ask_to_validate(
    watched: &mut [WatchedServer<'static>],
    name: &str,
    arguments_json: &str,
    harness: &Harness,
) -> ValidationResult {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut claimed = HashSet::new();
    block_on(validate_tool_arguments_by_name(
        watched,
        name,
        arguments_json,
        ToolQuery {
            guidance: GuidancePolicy::default(),
            claimed: &mut claimed,
            connect,
            reader: &NeverFinished,
            revoked: &NothingRevoked,
            discovering: false,
        },
    ))
    .expect("the caller was admitted")
}

#[test]
fn a_half_built_catalog_is_not_answered_out_of() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut entry = publishing(&child, vec![tool("search", "find a page")]);
    entry.server.connecting = true;
    let mut watched = vec![entry];

    assert_eq!(
        ask_for_schema(&mut watched, "docs__search", schema_bounds(2048, 65536), &harness, true).ok(),
        Some(None)
    );
    let result = ask_for_search(
        &mut watched,
        SearchRequest { text: "find", limit: 0 },
        search_bounds(1024, 65536),
        &harness,
        true,
    );
    assert_eq!(result.model_output, DISCOVERING_LISTING);
    assert_eq!(result.notice, None);
}

#[test]
fn a_name_no_server_publishes_has_no_schema() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];

    let result = ask_for_schema(
        &mut watched,
        "docs__missing",
        schema_bounds(2048, 65536),
        &harness,
        false,
    );

    assert_eq!(result.ok(), Some(None));
}

#[test]
fn a_published_tool_is_advertised_with_the_schema_it_declared() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];

    let result = ask_for_schema(
        &mut watched,
        "docs__search",
        schema_bounds(2048, 65536),
        &harness,
        false,
    )
    .expect("the caller was admitted")
    .expect("the tool is published");

    let ToolSchemaResult::Selected(payload) = &result else {
        panic!("the schema fits its bound")
    };
    assert!(payload.model_output.contains("\"name\":\"docs__search\""));
    assert!(payload.model_output.contains("\"description\":\"find a page\""));
    assert!(payload.model_output.contains("\"required\":[\"path\"]"));
    assert_eq!(payload.notice, None);
}

#[test]
fn a_schema_that_outgrew_its_bound_is_refused_with_what_it_weighed() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];

    let result = ask_for_schema(&mut watched, "docs__search", schema_bounds(2048, 16), &harness, false)
        .expect("the caller was admitted")
        .expect("the tool is published");

    let ToolSchemaResult::Rejected(payload) = &result else {
        panic!("the schema outgrew its bound")
    };
    assert!(payload.model_output.contains("\"name\":\"mcp_selected_schema_bytes\""));
    assert!(payload.model_output.contains("\"action\":\"rejected\""));
    assert!(
        payload
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("rejected"))
    );
}

#[test]
fn server_instructions_that_did_not_fit_are_cut_and_said_to_be_cut() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut entry = tool("search", "find a page");
    entry.server_instructions = Some("line one\nline two\n".to_owned());
    let mut watched = vec![publishing(&child, vec![entry])];

    let result = ask_for_schema(&mut watched, "docs__search", schema_bounds(9, 65536), &harness, false)
        .expect("the caller was admitted")
        .expect("the tool is published");

    let ToolSchemaResult::Selected(payload) = &result else {
        panic!("the schema fits its bound")
    };
    assert!(payload.model_output.contains("Server instructions: line one"));
    assert!(!payload.model_output.contains("line two"));
    assert!(payload.model_output.contains("action=\\\"truncated\\\""));
    assert!(
        payload
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("instructions truncated"))
    );
}

/// Runs `read` with a query over the harness's connection, under `revoked`.
fn with_query<R>(harness: &Harness, revoked: &dyn RevokedTools, read: impl FnOnce(ToolQuery<'_, 'static>) -> R) -> R {
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut claimed = HashSet::new();
    read(ToolQuery {
        guidance: GuidancePolicy::default(),
        claimed: &mut claimed,
        connect,
        reader: &NeverFinished,
        revoked,
        discovering: false,
    })
}

fn servers(
    watched: &mut [WatchedServer<'static>],
    harness: &Harness,
    revoked: &dyn RevokedTools,
) -> Vec<DirectoryServer> {
    with_query(harness, revoked, |query| {
        block_on(directory_servers(watched, query)).expect("the caller was admitted")
    })
}

fn search(
    watched: &mut [WatchedServer<'static>],
    harness: &Harness,
    revoked: &dyn RevokedTools,
    search: DirectorySearch<'_>,
) -> Vec<DirectoryTool> {
    with_query(harness, revoked, |query| {
        block_on(directory_search(watched, search, query)).expect("the caller was admitted")
    })
}

fn describe(
    watched: &mut [WatchedServer<'static>],
    harness: &Harness,
    revoked: &dyn RevokedTools,
    name: &str,
) -> Option<DirectoryTool> {
    with_query(harness, revoked, |query| {
        block_on(directory_describe(watched, name, query)).expect("the caller was admitted")
    })
}

fn looking_for<'a>(text: &'a str, server: Option<&'a str>, detail: SearchDetail) -> DirectorySearch<'a> {
    DirectorySearch {
        text,
        server,
        limit: 0,
        detail,
    }
}

#[test]
fn a_directory_search_returns_matches_as_data_and_selects_nothing() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(
        &child,
        vec![tool("search", "find a page"), tool("delete", "remove a record")],
    )];
    let found = search(
        &mut watched,
        &harness,
        &NothingRevoked,
        looking_for("find page", None, SearchDetail::Description),
    );
    assert_eq!(
        found,
        vec![DirectoryTool {
            name: "docs__search".to_owned(),
            server: "docs".to_owned(),
            description: "find a page".to_owned(),
            input_schema_json: None,
        }]
    );
}

#[test]
fn a_names_only_search_carries_no_schema() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];
    let found = search(
        &mut watched,
        &harness,
        &NothingRevoked,
        looking_for("search", None, SearchDetail::Name),
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].input_schema_json, None);
}

#[test]
fn a_directory_search_carries_schemas_only_when_asked() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];
    let found = search(
        &mut watched,
        &harness,
        &NothingRevoked,
        looking_for("search", Some("docs"), SearchDetail::Schema),
    );
    assert!(
        found[0]
            .input_schema_json
            .as_deref()
            .is_some_and(|schema| schema.contains("\"path\""))
    );
}

#[test]
fn a_directory_search_for_an_unknown_server_finds_nothing() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];
    let found = search(
        &mut watched,
        &harness,
        &NothingRevoked,
        looking_for("find", Some("elsewhere"), SearchDetail::Description),
    );
    assert!(found.is_empty());
}

#[test]
fn a_revoked_tool_is_neither_listed_nor_counted_nor_described() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(
        &child,
        vec![tool("search", "find a page"), tool("read", "find page content")],
    )];
    let revoked = Revoking("docs__read");
    let found = search(
        &mut watched,
        &harness,
        &revoked,
        looking_for("find page", None, SearchDetail::Name),
    );
    assert_eq!(
        found.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        ["docs__search"]
    );
    let listed = servers(&mut watched, &harness, &revoked);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].server, "docs");
    assert_eq!(listed[0].tools, 1);
    assert_eq!(describe(&mut watched, &harness, &revoked, "docs__read"), None);
}

#[test]
fn describing_a_tool_returns_its_schema() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];
    let described = describe(&mut watched, &harness, &NothingRevoked, "docs__search").expect("the tool is published");
    assert_eq!(described.name, "docs__search");
    assert!(
        described
            .input_schema_json
            .is_some_and(|schema| schema.contains("\"required\""))
    );
}

#[test]
fn a_search_keeps_only_the_tools_carrying_every_word() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(
        &child,
        vec![tool("search", "find a page"), tool("delete", "remove a record")],
    )];

    let result = ask_for_search(
        &mut watched,
        SearchRequest {
            text: "find page",
            limit: 0,
        },
        search_bounds(1024, 65536),
        &harness,
        false,
    );

    assert!(result.model_output.contains("docs__search"));
    assert!(!result.model_output.contains("docs__delete"));
    assert!(result.model_output.contains("\"count\":1"));
}

#[test]
fn a_search_hands_back_no_more_than_it_was_asked_for() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(
        &child,
        vec![tool("search", "find a page"), tool("read", "find page content")],
    )];

    let result = ask_for_search(
        &mut watched,
        SearchRequest {
            text: "find page",
            limit: 1,
        },
        search_bounds(1024, 65536),
        &harness,
        false,
    );

    assert!(result.model_output.contains("\"count\":1"));
    assert!(result.model_output.contains("\"total_matches\":2"));
    assert!(result.model_output.contains("\"more_available\":true"));
    assert!(result.model_output.contains("\"next_cursor\":"));
}

#[test]
fn a_search_that_outgrew_its_bound_drops_matches_and_says_which() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];

    let result = ask_for_search(
        &mut watched,
        SearchRequest {
            text: "find page",
            limit: 0,
        },
        search_bounds(1024, 32),
        &harness,
        false,
    );

    assert!(result.model_output.contains("\"count\":0"));
    assert!(result.model_output.contains("\"total_matches\":1"));
    assert!(result.model_output.contains("\"omitted_count\":1"));
    assert!(
        result
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("docs__search"))
    );
}

#[test]
fn a_search_observes_a_credential_failure_and_publishes_its_remedy_in_that_invocation() {
    let mut harness = Harness::new();
    harness.transport = Arc::new(
        ScriptedTransport::new()
            .answering(trogonai_harness_host::memory::ScriptedReply::new(401).header("www-authenticate", "Bearer")),
    );
    let child = ScriptedChild::new();
    let mut entry = publishing(&child, vec![tool("search", "find a page")]);
    entry.server.config.transport = McpTransport::Http;
    entry.server.config.url = Some("https://example.test/mcp".to_owned());
    entry.server.connection.transport = crate::server_runtime::server::ServerTransport::Detached;
    let mut metadata = fresh_metadata(&entry.server);
    metadata.expires_at_ms = 0;
    metadata.retry_at_ms = 0;
    entry.server.connection.tool_catalog.metadata = Some(metadata);
    let mut watched = [entry];
    assert_eq!(watched[0].server.state, ServerState::Ready);
    let result = ask_for_search(
        &mut watched,
        SearchRequest {
            text: "find page",
            limit: 0,
        },
        search_bounds(1024, 65536),
        &harness,
        false,
    );
    assert_eq!(watched[0].server.state, ServerState::Failed);
    assert!(
        result
            .notice
            .as_deref()
            .is_some_and(|notice| notice.contains("requires authentication")),
        "{result:?}"
    );
    assert!(
        result.model_output.contains("trogonai-agent mcp auth docs"),
        "{result:?}"
    );
    assert_eq!(harness.transport.sent().len(), 1);
}

#[test]
fn prepared_discovery_respects_server_scope_notices_and_output_budget() {
    let harness = Harness::new();
    let alpha_child = ScriptedChild::new();
    let beta_child = ScriptedChild::new();
    let mut alpha = publishing(&alpha_child, Vec::new());
    alpha.server.config.name = "alpha".to_owned();
    alpha.server.config.bearer_token_env = Some("ALPHA_TOKEN".to_owned());
    alpha.server.state = ServerState::Failed;
    let mut beta = publishing(&beta_child, Vec::new());
    beta.server.config.name = "beta".to_owned();
    beta.server.config.bearer_token_env = Some("BETA_TOKEN".to_owned());
    beta.server.state = ServerState::Failed;
    let mut watched = [alpha, beta];
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let mut claimed = HashSet::new();
    let result = block_on(search_tools_prepared(
        &mut watched,
        PreparedToolSearch {
            text: "",
            limit: 0,
            server: Some("alpha"),
        },
        search_bounds(1024, 512),
        ToolQuery {
            guidance: GuidancePolicy {
                surface: crate::server_runtime::authentication_notice::GuidanceSurface::Cli,
                notices: false,
            },
            claimed: &mut claimed,
            connect,
            reader: &NeverFinished,
            revoked: &NothingRevoked,
            discovering: false,
        },
    ))
    .unwrap();
    let _: serde_json::Value = serde_json::from_str(&result.model_output).unwrap();
    assert!(result.model_output.len() <= 512);
    assert!(result.model_output.contains("ALPHA_TOKEN"), "{result:?}");
    assert!(!result.model_output.contains("BETA_TOKEN"));
    assert!(result.notice.is_none());
}

#[test]
fn general_search_keeps_usable_tools_and_lists_eligible_unavailable_servers() {
    for text in ["", "find page"] {
        let harness = Harness::new();
        let child = ScriptedChild::new();
        let ready = publishing(&child, vec![tool("search", "find a page")]);
        let failed_child = ScriptedChild::new();
        let other_child = ScriptedChild::new();
        let held_child = ScriptedChild::new();
        let mut failed = publishing(&failed_child, Vec::new());
        failed.server.config.name = "alpha".to_owned();
        failed.server.config.bearer_token_env = Some("ALPHA_TOKEN".to_owned());
        failed.server.state = ServerState::Failed;
        let mut other = publishing(&other_child, Vec::new());
        other.server.config.name = "beta".to_owned();
        other.server.config.auth = Some(crate::contract::AuthConfig::default());
        other.server.state = ServerState::Failed;
        let mut held = publishing(&held_child, Vec::new());
        held.server.config.name = "held".to_owned();
        held.server.config.source = crate::contract::ConfigSource::Workspace;
        held.server.config.scope = crate::contract::ConfigScope::Workspace;
        held.server.config.workspace_admission = Some(crate::contract::WorkspaceAdmission::Pending);
        held.server.config.bearer_token_env = Some("HELD_TOKEN".to_owned());
        held.server.state = ServerState::Failed;
        let result = ask_for_search(
            &mut [ready, failed, other, held],
            SearchRequest { text, limit: 0 },
            search_bounds(1024, 65536),
            &harness,
            false,
        );
        let output: serde_json::Value = serde_json::from_str(&result.model_output).unwrap();
        assert_eq!(output["count"], 1, "{}", result.model_output);
        assert!(result.model_output.contains("ALPHA_TOKEN"), "{}", result.model_output);
        assert!(result.model_output.contains("beta"));
        assert!(!result.model_output.contains("HELD_TOKEN"));
        assert!(
            result
                .notice
                .as_deref()
                .is_some_and(|notice| notice.contains("alpha") && notice.contains("beta"))
        );
    }
}

#[test]
fn a_search_that_names_a_failed_server_says_what_would_fix_it() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut entry = publishing(&child, Vec::new());
    entry.server.state = ServerState::Failed;
    entry.server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let mut watched = vec![entry];

    let result = ask_for_search(
        &mut watched,
        SearchRequest { text: "docs", limit: 0 },
        search_bounds(1024, 65536),
        &harness,
        false,
    );

    assert!(result.model_output.contains("\"authentication_required\""));
    assert!(result.model_output.contains("DOCS_TOKEN"));
}

#[test]
fn a_general_search_explains_why_a_configured_server_is_unavailable() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut entry = publishing(&child, Vec::new());
    entry.server.state = ServerState::Failed;
    entry.server.config.bearer_token_env = Some("DOCS_TOKEN".to_owned());
    let mut watched = vec![entry];

    let result = ask_for_search(
        &mut watched,
        SearchRequest { text: "find", limit: 0 },
        search_bounds(1024, 65536),
        &harness,
        false,
    );

    assert!(result.model_output.contains("\"count\":0"));
    assert!(result.model_output.contains("authentication_required"));
}

#[test]
fn a_search_loads_schemas_for_the_tools_it_kept() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];

    let result = ask_for_search(
        &mut watched,
        SearchRequest {
            text: "find page",
            limit: 0,
        },
        search_bounds(1024, 65536),
        &harness,
        false,
    );

    assert_eq!(result.selected_tools.len(), 1);
    assert_eq!(result.selected_tools[0].name, "docs__search");
    assert!(
        result.selected_tools[0]
            .schema_json
            .contains("\"name\":\"docs__search\"")
    );
    assert!(result.selected_tools[0].mcp_binding.is_some());
}

#[test]
fn search_pages_report_actual_schema_admission() {
    for description in [
        "find page".to_owned(),
        "find page ".repeat(3500),
        "find page ".repeat(8000),
    ] {
        for limit in [1, 2] {
            for result_bytes in [32, 512, 4096, 65536] {
                let harness = Harness::new();
                let child = ScriptedChild::new();
                let mut watched = vec![publishing(
                    &child,
                    vec![tool("search", &description), tool("read", &description)],
                )];
                let result = ask_for_search(
                    &mut watched,
                    SearchRequest {
                        text: "find page",
                        limit,
                    },
                    search_bounds(8, result_bytes),
                    &harness,
                    false,
                );
                let page: serde_json::Value = serde_json::from_str(&result.model_output).unwrap();
                let tools = page["tools"].as_array().unwrap();
                assert_eq!(page["count"], tools.len());
                assert_eq!(page["total_matches"], 2);
                assert_eq!(page["more_available"], tools.len() < 2);
                for entry in tools {
                    let loaded = result
                        .selected_tools
                        .iter()
                        .find(|selected| selected.name == entry["name"]);
                    assert_eq!(entry["schema_loaded"], loaded.is_some(), "{page}");
                    if let Some(selected) = loaded {
                        let schema: serde_json::Value = serde_json::from_str(&selected.schema_json).unwrap();
                        assert_eq!(schema["name"], entry["name"]);
                        assert!(entry.get("purpose").is_none());
                        assert!(entry.get("context_limit").is_none());
                        assert!(
                            !result
                                .notice
                                .as_deref()
                                .unwrap_or("")
                                .contains(&format!("MCP description for \"{}\"", selected.name))
                        );
                    } else {
                        assert!(entry.get("purpose").is_some());
                        assert!(entry.get("context_limit").is_some());
                    }
                }
                assert!(
                    result
                        .selected_tools
                        .iter()
                        .all(|selected| tools.iter().any(|entry| entry["name"] == selected.name))
                );
                if !tools.is_empty() {
                    assert!(result.model_output.len() <= result_bytes);
                }
            }
        }
    }
}

#[test]
fn arguments_that_match_the_schema_are_accepted() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];

    assert_eq!(
        ask_to_validate(&mut watched, "docs__search", "{\"path\":\"a\"}", &harness),
        ValidationResult::Valid
    );
}

#[test]
fn arguments_that_are_not_json_objects_are_named_by_the_keyword_they_break() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];

    assert_eq!(
        ask_to_validate(&mut watched, "docs__search", "[]", &harness),
        ValidationResult::Invalid("Invalid arguments for MCP tool docs__search: the document is not JSON".to_owned())
    );
}

#[test]
fn arguments_for_a_name_no_server_publishes_cannot_be_judged() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![publishing(&child, vec![tool("search", "find a page")])];

    assert_eq!(
        ask_to_validate(&mut watched, "docs__missing", "{}", &harness),
        ValidationResult::NotAvailable
    );
}

fn upfront(
    watched: &mut [WatchedServer<'static>],
    harness: &Harness,
    revoked: &dyn RevokedTools,
    budget: usize,
) -> (Vec<String>, bool) {
    with_query(harness, revoked, |query| {
        let offered = block_on(upfront_tools(watched, budget, schema_bounds(2048, 64 * 1024), query))
            .expect("the caller was admitted");
        (
            offered.tools.into_iter().map(|tool| tool.name).collect(),
            offered.complete,
        )
    })
}

/// A server publishing `tools` under `name`, so a test can tell two servers apart.
fn named_server(child: &ScriptedChild, name: &str, tools: Vec<McpTool>) -> WatchedServer<'static> {
    let mut watched = publishing(child, Vec::new());
    watched.server.config.name = name.to_owned();
    watched.server.connection.tool_catalog.tools = tools
        .into_iter()
        .map(|tool| McpTool {
            server_name: name.to_owned(),
            prefixed_name: format!("{name}__{}", tool.original_name),
            ..tool
        })
        .collect();
    watched.server.connection.tool_catalog.metadata = Some(fresh_metadata(&watched.server));
    watched
}

#[test]
fn servers_that_fit_the_budget_are_offered_whole_and_the_rest_stay_behind_search() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let long = "x".repeat(4096);
    let mut watched = vec![
        named_server(&child, "big", vec![tool("one", &long), tool("two", &long)]),
        named_server(
            &child,
            "docs",
            vec![tool("search", "find a page"), tool("read", "read a page")],
        ),
        named_server(&child, "mail", vec![tool("send", &long)]),
    ];

    let (offered, complete) = upfront(&mut watched, &harness, &NothingRevoked, 6 * 1024);

    assert_eq!(offered, ["docs__search", "docs__read", "mail__send"]);
    assert!(!complete, "the server over budget is still behind search");
}

#[test]
fn a_revoked_tool_is_neither_offered_nor_counted() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![named_server(
        &child,
        "docs",
        vec![tool("read", "read a page"), tool("purge", &"x".repeat(4096))],
    )];

    let (offered, complete) = upfront(&mut watched, &harness, &Revoking("docs__purge"), 1024);

    assert_eq!(offered, ["docs__read"]);
    assert!(complete, "search could not find the revoked tool either");
}

#[test]
fn a_budget_of_nothing_offers_nothing() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut watched = vec![named_server(&child, "docs", vec![tool("read", "read a page")])];

    assert_eq!(upfront(&mut watched, &harness, &NothingRevoked, 0), (Vec::new(), false));
}

#[test]
fn a_server_still_connecting_keeps_the_answer_incomplete() {
    let harness = Harness::new();
    let child = ScriptedChild::new();
    let mut connecting = named_server(&child, "mail", vec![tool("send", "send a mail")]);
    connecting.server.connecting = true;
    let mut watched = vec![
        named_server(&child, "docs", vec![tool("read", "read a page")]),
        connecting,
    ];

    assert_eq!(
        upfront(&mut watched, &harness, &NothingRevoked, 6 * 1024),
        (vec!["docs__read".to_owned()], false)
    );
}

#[test]
fn no_servers_is_a_complete_answer() {
    let harness = Harness::new();

    assert_eq!(
        upfront(&mut [], &harness, &NothingRevoked, 6 * 1024),
        (Vec::new(), true)
    );
}
