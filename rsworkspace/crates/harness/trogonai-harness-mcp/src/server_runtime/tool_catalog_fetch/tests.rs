use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, Command, HttpTransport, NoEnvironment, SecretStore, Timer};
use trogonai_harness_types::Credential;

use super::*;
use crate::access_policy::{Target, View};
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::credentials::Credentials;
use crate::runtime::{Access, LiveViewProvider, ResolvedLiveView, RuntimeError, ScopedAccess};
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::stdio_dispatcher::Dispatcher;

const ENDPOINT: &str = "https://example.test/mcp";
const DEADLINE_MS: i64 = 1_000;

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

fn view() -> View {
    View {
        owner_id: "owner".to_owned(),
        parent_id: "parent".to_owned(),
        runtime_generation: 1,
        features_visible: true,
        servers: vec![crate::access_policy::ServerIdentity {
            authority_id: 0,
            name: "docs".to_owned(),
            source: crate::contract::ConfigSource::Profile,
            scope: crate::contract::ConfigScope::Profile,
            connection_generation: 1,
            catalog_generation: 1,
            auth_generation: 1,
        }],
        tools: vec![crate::access_policy::ToolIdentity {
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

fn live() -> FixedView {
    FixedView(ResolvedLiveView {
        authority_generation: 5,
        view: view(),
        action_authority_generation: 0,
    })
}

fn answered(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "application/json")
        .body(body.as_bytes())
}

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    cancelled: AtomicBool,
    home: Arc<MemoryPrivateDir>,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    limits: tools::Limits,
}

impl Harness {
    fn answering(pages: &[&str]) -> Self {
        let mut transport = ScriptedTransport::new();
        for page in pages {
            transport = transport.answering(answered(page));
        }
        Self::scripted(transport)
    }

    fn scripted(transport: ScriptedTransport) -> Self {
        Self {
            transport: Arc::new(transport),
            timer: FixedTimer::on(FixedClock::new()),
            cancelled: AtomicBool::new(false),
            home: MemoryPrivateDir::new(),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            limits: tools::Limits::default(),
        }
    }

    fn seams(&self) -> PostSeams<'_> {
        PostSeams {
            http: self.transport.as_ref(),
            clock: self.timer.clock(),
            timer: &self.timer,
        }
    }

    fn fetch<'call>(
        &'call self,
        lifecycle: &'call CredentialLifecycle<'call>,
        access: Access<'call>,
        admitted_generation: u64,
    ) -> ToolCatalogFetch<'call> {
        ToolCatalogFetch {
            seams: self.seams(),
            control: OperationControl::until(DEADLINE_MS, Some(&self.cancelled)),
            lifecycle,
            access: AuthEffectAccess {
                access,
                runtime_generation: admitted_generation,
                target: Target::ToolServer("docs"),
            },
            environment: &NoEnvironment,
            app_version: "1",
            limits: &self.limits,
        }
    }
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

const LEGACY_HANDSHAKE: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18"}}"#;

const FIRST_PAGE: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"write","inputSchema":{"type":"object"}}],"nextCursor":"r-page"}}"#;

const LAST_PAGE: &str =
    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

const STDIO_FIRST_PAGE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"tools":[{"name":"write","inputSchema":{"type":"object"}}],"nextCursor":"r-page"}}"#;

const STDIO_LAST_PAGE: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

fn legacy_fetch<'call>(
    harness: &'call Harness,
    access: Access<'call>,
    admitted_generation: u64,
) -> LegacyToolCatalogFetch<'call> {
    LegacyToolCatalogFetch {
        seams: harness.seams(),
        control: OperationControl::until(DEADLINE_MS, Some(&harness.cancelled)),
        access: AuthEffectAccess {
            access,
            runtime_generation: admitted_generation,
            target: Target::ToolServer("docs"),
        },
        app_version: "1",
        limits: &harness.limits,
    }
}

#[test]
fn a_listing_over_the_2025_transport_comes_back_as_one_catalog() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(ScriptedReply::json(LEGACY_HANDSHAKE).header("mcp-session-id", "s-1"))
            .answering(answered(FIRST_PAGE))
            .answering(answered(LAST_PAGE)),
    );
    let client = block_on(crate::legacy_streamable_http::initialize(
        harness.seams(),
        crate::legacy_streamable_http::InitializeOptions {
            url: ENDPOINT,
            static_headers: &[],
            request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            request_id: 1,
            limits: ResponseLimits {
                max_response_bytes: 64 * 1024,
                max_event_bytes: 8 * 1024,
            },
            control: LegacyControl::until(DEADLINE_MS),
        },
    ))
    .expect("the handshake succeeds")
    .client;
    let mut server = remote();

    let catalog = block_on(fetch_legacy_http_tool_catalog(
        &mut server,
        &client,
        legacy_fetch(&harness, Access::Unrestricted, 1),
    ))
    .expect("both pages were answered");

    let names: Vec<&str> = catalog.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["read", "write"]);
    assert_eq!(server.http_next_request_id, 3);
}

#[test]
fn a_listing_over_the_2025_transport_stops_when_the_authority_is_gone() {
    let harness = Harness::scripted(
        ScriptedTransport::new().answering(ScriptedReply::json(LEGACY_HANDSHAKE).header("mcp-session-id", "s-1")),
    );
    let client = block_on(crate::legacy_streamable_http::initialize(
        harness.seams(),
        crate::legacy_streamable_http::InitializeOptions {
            url: ENDPOINT,
            static_headers: &[],
            request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            request_id: 1,
            limits: ResponseLimits {
                max_response_bytes: 64 * 1024,
                max_event_bytes: 8 * 1024,
            },
            control: LegacyControl::until(DEADLINE_MS),
        },
    ))
    .expect("the handshake succeeds")
    .client;
    let mut server = remote();
    let captured = view();
    let provider = live();
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 4,
        live: &provider,
        action_authority_generation: 0,
    });

    let refusal = block_on(fetch_legacy_http_tool_catalog(
        &mut server,
        &client,
        legacy_fetch(&harness, access, 1),
    ))
    .expect_err("the authority the listing was admitted under is gone");

    assert!(matches!(
        refusal,
        ToolCatalogError::Access(AccessError::AuthorityChanged)
    ));
    assert_eq!(server.http_next_request_id, 1);
}

#[test]
fn a_listing_over_the_2024_transport_stops_when_the_authority_is_gone() {
    let harness = Harness::scripted(
        ScriptedTransport::new().answering(
            ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(b"event: endpoint\ndata: https://example.test/messages\n\n"),
        ),
    );
    let mut connection = block_on(SseConnection::connect(
        harness.seams(),
        crate::legacy_http_sse::ConnectOptions {
            url: "https://example.test/sse",
            static_headers: &[],
            initial_max_event_bytes: 8 * 1024,
            control: SseControl::until(DEADLINE_MS),
        },
    ))
    .expect("the stream names its endpoint");
    let mut server = remote();
    let captured = view();
    let provider = live();
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 4,
        live: &provider,
        action_authority_generation: 0,
    });

    let refusal = block_on(fetch_legacy_sse_tool_catalog(
        &mut server,
        &mut connection,
        legacy_fetch(&harness, access, 1),
    ))
    .expect_err("the authority the listing was admitted under is gone");

    assert!(matches!(
        refusal,
        ToolCatalogError::Access(AccessError::AuthorityChanged)
    ));
    assert_eq!(server.http_next_request_id, 1);
}

#[test]
fn a_listing_from_a_child_process_comes_back_as_one_catalog() {
    let child = ScriptedChild::new()
        .saying(format!("{STDIO_FIRST_PAGE}\n"))
        .saying(format!("{STDIO_LAST_PAGE}\n"));
    let timer = FixedTimer::on(FixedClock::new());
    let dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 64 * 1024)).expect("the scripted child starts");
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
    let limits = tools::Limits::default();

    let catalog = block_on(fetch_stdio_tool_catalog(
        &mut server,
        StdioToolCatalogFetch {
            seams: DispatcherSeams {
                clock: timer.clock(),
                timer: &timer,
            },
            control: RequestControl::default(),
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            app_version: "1",
            limits: &limits,
        },
    ))
    .expect("both pages were answered");

    let names: Vec<&str> = catalog.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["read", "write"]);
}

#[test]
fn a_child_process_that_is_gone_has_no_catalog_to_read() {
    let timer = FixedTimer::on(FixedClock::new());
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    let limits = tools::Limits::default();

    let refusal = block_on(fetch_stdio_tool_catalog(
        &mut server,
        StdioToolCatalogFetch {
            seams: DispatcherSeams {
                clock: timer.clock(),
                timer: &timer,
            },
            control: RequestControl::default(),
            access: AuthEffectAccess {
                access: Access::Unrestricted,
                runtime_generation: 1,
                target: Target::ToolServer("docs"),
            },
            app_version: "1",
            limits: &limits,
        },
    ))
    .expect_err("there is nothing to ask");

    assert!(matches!(
        refusal,
        ToolCatalogError::Request(RequestError::ConnectionClosed)
    ));
}

fn current_fetch<'call>(
    harness: &'call Harness,
    lifecycle: &'call CredentialLifecycle<'call>,
) -> CurrentToolCatalogFetch<'call> {
    CurrentToolCatalogFetch {
        seams: harness.seams(),
        control: OperationControl::until(DEADLINE_MS, Some(&harness.cancelled)),
        lifecycle,
        access: AuthEffectAccess {
            access: Access::Unrestricted,
            runtime_generation: 1,
            target: Target::ToolServer("docs"),
        },
        environment: &NoEnvironment,
        app_version: "1",
        limits: &harness.limits,
    }
}

#[test]
fn a_child_process_is_read_over_the_pipe_the_handshake_opened() {
    let child = ScriptedChild::new()
        .saying(format!("{STDIO_FIRST_PAGE}\n"))
        .saying(format!("{STDIO_LAST_PAGE}\n"));
    let harness = Harness::scripted(ScriptedTransport::new());
    let dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 64 * 1024)).expect("the scripted child starts");
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));

    let fetched = block_on(fetch_current_tool_catalog(
        &mut server,
        &mut HttpRequestIds::Server,
        current_fetch(&harness, &lifecycle),
    ))
    .expect("both pages were answered");

    let names: Vec<&str> = fetched.catalog.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["read", "write"]);
    assert_eq!(fetched.auth_identity, None);
}

#[test]
fn a_remote_holding_a_2025_connection_open_is_read_over_it() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(ScriptedReply::json(LEGACY_HANDSHAKE).header("mcp-session-id", "s-1"))
            .answering(answered(FIRST_PAGE))
            .answering(answered(LAST_PAGE)),
    );
    let client = block_on(crate::legacy_streamable_http::initialize(
        harness.seams(),
        crate::legacy_streamable_http::InitializeOptions {
            url: ENDPOINT,
            static_headers: &[],
            request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            request_id: 1,
            limits: ResponseLimits {
                max_response_bytes: 64 * 1024,
                max_event_bytes: 8 * 1024,
            },
            control: LegacyControl::until(DEADLINE_MS),
        },
    ))
    .expect("the handshake succeeds")
    .client;
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote();
    server.connection.transport = ServerTransport::LegacyHttp(Box::new(client));

    let fetched = block_on(fetch_current_tool_catalog(
        &mut server,
        &mut HttpRequestIds::Server,
        current_fetch(&harness, &lifecycle),
    ))
    .expect("both pages were answered");

    let names: Vec<&str> = fetched.catalog.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["read", "write"]);
    assert!(fetched.auth_identity.is_some());
    assert!(matches!(server.connection.transport, ServerTransport::LegacyHttp(_)));
}

#[test]
fn a_remote_with_nothing_open_is_posted_to() {
    let harness = Harness::answering(&[FIRST_PAGE, LAST_PAGE]);
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote();
    server.auth_credentials = Some(credentials("access-1"));

    let fetched = block_on(fetch_current_tool_catalog(
        &mut server,
        &mut HttpRequestIds::Server,
        current_fetch(&harness, &lifecycle),
    ))
    .expect("both pages were answered");

    assert_eq!(fetched.catalog.tools.len(), 2);
    assert!(fetched.auth_identity.is_some());
}

#[test]
fn an_event_stream_server_with_nothing_open_has_no_catalog_to_read() {
    let harness = Harness::scripted(ScriptedTransport::new());
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Sse,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    });

    let refusal = block_on(fetch_current_tool_catalog(
        &mut server,
        &mut HttpRequestIds::Server,
        current_fetch(&harness, &lifecycle),
    ))
    .expect_err("there is nothing to read over");

    assert!(matches!(
        refusal,
        ToolCatalogError::Request(RequestError::ConnectionClosed)
    ));
}

#[test]
fn a_listing_that_pages_comes_back_as_one_catalog() {
    let harness = Harness::answering(&[
        r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"write","inputSchema":{"type":"object"}}],"nextCursor":"r-page"}}"#,
        r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#,
    ]);
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote();
    server.auth_credentials = Some(credentials("access-1"));
    let mut request_ids = HttpRequestIds::Server;

    let fetched = block_on(fetch_modern_http_tool_catalog(
        &mut server,
        &mut request_ids,
        harness.fetch(&lifecycle, Access::Unrestricted, 1),
    ))
    .expect("both pages were answered");

    let names: Vec<&str> = fetched.catalog.tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["read", "write"]);
    assert!(fetched.auth_identity.is_some());
    assert_eq!(server.http_next_request_id, 3);
}

#[test]
fn a_page_the_server_answered_with_an_error_stops_the_listing() {
    let harness = Harness::answering(&[r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32000,"message":"no"}}"#]);
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote();
    server.auth_credentials = Some(credentials("access-1"));
    let mut request_ids = HttpRequestIds::Server;

    let refusal = block_on(fetch_modern_http_tool_catalog(
        &mut server,
        &mut request_ids,
        harness.fetch(&lifecycle, Access::Unrestricted, 1),
    ))
    .expect_err("an error is not a listing");

    assert!(matches!(refusal, ToolCatalogError::Page(tools::Error::ProtocolFailure)));
}

#[test]
fn an_authority_that_no_longer_stands_never_asks_for_a_page() {
    let harness = Harness::answering(&[]);
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let mut server = remote();
    server.auth_credentials = Some(credentials("access-1"));
    let captured = view();
    let provider = live();
    let mut request_ids = HttpRequestIds::Server;
    let access = Access::Scoped(ScopedAccess {
        captured: &captured,
        admission_authority_generation: 4,
        live: &provider,
        action_authority_generation: 0,
    });

    let refusal = block_on(fetch_modern_http_tool_catalog(
        &mut server,
        &mut request_ids,
        harness.fetch(&lifecycle, access, 1),
    ))
    .expect_err("the authority the listing was admitted under is gone");

    assert!(matches!(
        refusal,
        ToolCatalogError::Access(AccessError::AuthorityChanged)
    ));
    assert_eq!(server.http_next_request_id, 1);
}
