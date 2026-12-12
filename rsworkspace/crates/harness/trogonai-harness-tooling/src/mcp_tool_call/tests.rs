use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer};
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::call_result::CallStatus;
use trogonai_harness_mcp::contract::McpTransport;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::feature_cache::{CacheScope, Freshness, SnapshotMetadata};
use trogonai_harness_mcp::features::tools;
use trogonai_harness_mcp::server_runtime::McpTool;
use trogonai_harness_mcp::server_runtime::catalog::McpServerConfig;
use trogonai_harness_mcp::server_runtime::catalog_store::tools_cache_key;
use trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic;
use trogonai_harness_mcp::server_runtime::connection::ConnectionControl;
use trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle;
use trogonai_harness_mcp::server_runtime::digest::auth_identity_for_headers;
use trogonai_harness_mcp::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use trogonai_harness_mcp::server_runtime::server::NoLegacyUrlWaiters;
use trogonai_harness_mcp::streamable_http::PostSeams;
use trogonai_harness_mcp::tool_subscription::ReaderFinish;

use super::*;

const ENDPOINT: &str = "https://example.test/mcp";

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
    fn answering(reply: ScriptedReply) -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new().answering(reply)),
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

    fn silent() -> Self {
        Self::answering(ScriptedReply::new(200))
    }

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Http,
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

fn tool() -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: "read".to_owned(),
        prefixed_name: "mcp__docs__read".to_owned(),
        title: None,
        description: String::new(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: "read".to_owned(),
        server_instructions: None,
    }
}

fn published(transport: McpTransport) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    });
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.tools = vec![tool()];
    server.connection.tool_catalog.metadata = Some(SnapshotMetadata {
        key: tools_cache_key(&server, CacheScope::Public, auth_identity_for_headers(&[])),
        connection_generation: server.connection_generation,
        catalog_generation: server.catalog_generation,
        fetched_at_ms: 0,
        expires_at_ms: 60_000,
        scope: CacheScope::Public,
        freshness: Freshness::Fresh,
        refresh_attempt: 0,
        retry_at_ms: 30_000,
        content_digest: [1; 32],
        subscription: None,
    });
    server
}

fn server_id() -> McpServerId {
    McpServerId::new("docs").expect("a server name")
}

fn tool_name() -> ToolName {
    ToolName::new("mcp__docs__read").expect("a tool name")
}

fn call<'call, 'reader>(
    connect: ServerConnect<'call>,
    reader: &'reader NeverFinished,
    server_id: &'call McpServerId,
    tool_name: &'call ToolName,
    limit: OutputLimit,
) -> RemoteToolCall<'call, 'reader> {
    RemoteToolCall {
        connect,
        reader,
        server_id,
        tool_name,
        arguments_json: "{}",
        limit,
        deadline_ms: 60_000,
        retiring: None,
        host: None,
        catalog_invalidated: false,
        options: CallOptions {
            requests: None,
            cancel_flag: None,
            progress: None,
            input_responder: None,
            continuation: None,
            access: Access::Unrestricted,
            meta: trogonai_harness_mcp::runtime::CallMeta::default(),
        },
    }
}

#[test]
fn a_dynamic_call_whose_refresh_is_temporarily_unavailable_did_not_run_and_can_be_retried() {
    check_unsent_refresh_guidance(false);
}

#[test]
fn a_legacy_dynamic_call_whose_refresh_is_temporarily_unavailable_did_not_run_and_can_be_retried() {
    check_unsent_refresh_guidance(true);
}

fn check_unsent_refresh_guidance(legacy: bool) {
    struct RenewingCaller(Harness, bool);
    #[async_trait::async_trait(?Send)]
    impl trogonai_harness_mcp::runtime::DynamicToolCaller for RenewingCaller {
        async fn call(
            &self,
            _name: &str,
            _arguments: &str,
        ) -> Result<Option<CallResult>, trogonai_harness_mcp::runtime::RuntimeError> {
            let authorizer = authorizer(&self.0.transport);
            let store = credential_store(&self.0.home);
            let lifecycle = lifecycle(&authorizer, &store, &self.0);
            let publication = self.0.publication();
            let connect = self.0.connect(&publication, &lifecycle);
            let credentials = trogonai_harness_mcp::credentials::Credentials {
                endpoint: ENDPOINT.to_owned(),
                resource: ENDPOINT.to_owned(),
                issuer: "https://issuer.test".to_owned(),
                client_id: Some("test-client".to_owned()),
                client_secret: None,
                access_token: trogonai_harness_types::Credential::new("expired-access").unwrap(),
                refresh_token: Some(trogonai_harness_types::Credential::new("stored-refresh").unwrap()),
                scope: String::new(),
                token_type: "Bearer".to_owned(),
                token_endpoint_auth_method: "none".to_owned(),
                expires_at_ms: 0,
                authorization_endpoint: Some("https://issuer.test/authorize".to_owned()),
                token_endpoint: "https://issuer.test/token".to_owned(),
                revocation_endpoint: None,
            };
            store.save("docs", &credentials, &self.0.cancel).await.unwrap();
            let mut watched = WatchedServer {
                server: published(McpTransport::Http),
                subscription: None,
            };
            watched.server.stdio_protocol = StdioProtocol::Modern;
            if self.1 {
                let setup = ScriptedTransport::new().answering(ScriptedReply::json(r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{},"serverInfo":{"name":"fixture","version":"1"}}}"#));
                let client = trogonai_harness_mcp::legacy_streamable_http::initialize(
                    PostSeams {
                        http: &setup,
                        clock: self.0.timer.clock(),
                        timer: &self.0.timer,
                    },
                    trogonai_harness_mcp::legacy_streamable_http::InitializeOptions {
                        url: ENDPOINT,
                        static_headers: &[],
                        request_body: r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
                        request_id: 1,
                        limits: ResponseLimits {
                            max_response_bytes: 65536,
                            max_event_bytes: 8192,
                        },
                        control: trogonai_harness_mcp::legacy_streamable_http::Control::until(60000),
                    },
                )
                .await
                .unwrap()
                .client;
                watched.server.connection.transport = ServerTransport::LegacyHttp(Box::new(client));
                watched.server.stdio_protocol = StdioProtocol::Legacy;
            }
            watched.server.auth_credentials = Some(credentials.clone());
            watched.server.auth_credentials_stored = true;
            let mut snapshot = ToolCallSnapshot::of(&watched.server, &tool()).unwrap();
            let result = call_tool_http(
                &mut watched,
                &mut HashSet::new(),
                &mut snapshot,
                call(
                    connect,
                    &NeverFinished,
                    &server_id(),
                    &tool_name(),
                    OutputLimit::DEFAULT,
                ),
            )
            .await;
            assert_eq!(watched.server.auth_credentials.as_ref(), Some(&credentials));
            let stored = store
                .load(
                    trogonai_harness_mcp::credential_store::CredentialQuery {
                        server_identity: "docs",
                        endpoint: ENDPOINT,
                        resource: None,
                        issuer: None,
                    },
                    &self.0.cancel,
                )
                .await
                .unwrap();
            assert_eq!(stored, Some(credentials));
            result
                .map(Some)
                .map_err(|error| trogonai_harness_mcp::runtime::RuntimeError::failed(error.to_string()))
        }
    }
    let harness = Harness::answering(ScriptedReply::new(503).body(b"temporarily unavailable"));
    let transport = Arc::clone(&harness.transport);
    #[allow(clippy::arc_with_non_send_sync)]
    let caller = Arc::new(RenewingCaller(harness, legacy));
    #[allow(clippy::arc_with_non_send_sync)]
    let registry = crate::Registry::new()
        .with(Arc::new(crate::mcp_registry::DynamicMcpTool::new(tool_name(), caller)))
        .unwrap();
    let dispatcher = crate::dispatch::Dispatcher::new(registry, Arc::new(trogonai_harness_contracts::AllowAll));
    let invocation = trogonai_harness_types::ToolCall::local(
        trogonai_harness_types::ToolCallId::new("refresh-call").unwrap(),
        tool_name(),
        "{}".to_owned(),
    );
    let context = trogonai_harness_contracts::ToolContext {
        cancel: CancelToken::new(),
        trace_parent: None,
        host: trogonai_harness_host::memory::memory_host(trogonai_harness_host::memory::MemoryFileSystem::new()),
        session_id: trogonai_harness_types::SessionId::new("refresh-session").unwrap(),
        call_id: invocation.id.clone(),
        mode: trogonai_harness_contracts::PermissionMode::Auto,
        workspace_roots: vec![std::path::PathBuf::from("/workspace")],
        home: None,
        tool_result_store: None,
    };
    let outcome = futures_executor::block_on(dispatcher.dispatch(&invocation, &context));
    assert!(transport.sent().iter().all(|request| {
        serde_json::from_slice::<serde_json::Value>(request.body.as_deref().unwrap_or_default())
            .ok()
            .is_none_or(|body| body["method"] != "tools/call")
    }));
    assert_eq!(transport.sent().len(), 1, "only the renewal issuer is contacted");
    assert!(outcome.content.contains("tool did not run"), "{}", outcome.content);
    assert!(outcome.content.contains("retry"), "{}", outcome.content);
}

#[test]
fn a_call_planned_against_a_catalog_that_has_moved_on_is_given_up_on() {
    let harness = Harness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let id = server_id();
    let name = tool_name();
    let mut watched = WatchedServer {
        server: published(McpTransport::Http),
        subscription: None,
    };
    let mut snapshot = ToolCallSnapshot::of(&watched.server, &tool()).expect("the catalog was published");
    watched.server.catalog_generation += 1;

    let refusal = futures_executor::block_on(call_tool_http(
        &mut watched,
        &mut HashSet::new(),
        &mut snapshot,
        call(connect, &reader, &id, &name, OutputLimit::DEFAULT),
    ))
    .expect_err("a call planned against a catalog nobody publishes is not sent");

    assert!(matches!(refusal, RemoteToolCallError::ToolCatalogChanged));
}

#[test]
fn a_stream_the_server_is_no_longer_holding_cannot_carry_a_call() {
    let harness = Harness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let id = server_id();
    let name = tool_name();
    let mut watched = WatchedServer {
        server: published(McpTransport::Sse),
        subscription: None,
    };
    let mut snapshot = ToolCallSnapshot::of(&watched.server, &tool()).expect("the catalog was published");

    let refusal = futures_executor::block_on(call_tool_sse(
        &mut watched,
        &mut HashSet::new(),
        &mut snapshot,
        call(connect, &reader, &id, &name, OutputLimit::DEFAULT),
    ))
    .expect_err("a detached server has nothing to send on");

    assert!(matches!(refusal, RemoteToolCallError::ConnectionClosed));
}

#[test]
fn a_modern_remote_answers_a_call_with_the_text_the_model_reads() {
    let harness = Harness::answering(
        ScriptedReply::new(200)
            .header("content-type", "application/json")
            .body(br#"{"jsonrpc":"2.0","id":1,"result":{"content":[{"type":"text","text":"hello"}]}}"#),
    );
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let id = server_id();
    let name = tool_name();
    let mut watched = WatchedServer {
        server: published(McpTransport::Http),
        subscription: None,
    };
    let mut snapshot = ToolCallSnapshot::of(&watched.server, &tool()).expect("the catalog was published");

    let result = futures_executor::block_on(call_tool_http(
        &mut watched,
        &mut HashSet::new(),
        &mut snapshot,
        call(connect, &reader, &id, &name, OutputLimit::DEFAULT),
    ))
    .expect("the server answered");

    assert_eq!(result.status, CallStatus::Success);
    assert!(result.model_output.contains("hello"));
    assert_eq!(watched.server.http_next_request_id, 2);
}

#[test]
fn an_answer_over_the_frame_cap_is_named_rather_than_read() {
    let oversized = format!(
        r#"{{"jsonrpc":"2.0","id":1,"result":{{"content":[{{"type":"text","text":"{}"}}]}}}}"#,
        "x".repeat(trogonai_harness_mcp::tool_image::MAX_RESULT_FRAME_BYTES + 1)
    );
    let harness = Harness::answering(
        ScriptedReply::new(200)
            .header("content-type", "application/json")
            .body(oversized.as_bytes()),
    );
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let id = server_id();
    let name = tool_name();
    let mut watched = WatchedServer {
        server: published(McpTransport::Http),
        subscription: None,
    };
    let mut snapshot = ToolCallSnapshot::of(&watched.server, &tool()).expect("the catalog was published");

    let result = futures_executor::block_on(call_tool_http(
        &mut watched,
        &mut HashSet::new(),
        &mut snapshot,
        call(
            connect,
            &reader,
            &id,
            &name,
            OutputLimit {
                max_bytes: OutputLimit::MIN_CONFIGURED_BYTES,
            },
        ),
    ))
    .expect("a frame too big to read is still an answer");

    assert_eq!(result.status, CallStatus::ProtocolFailure);
    assert!(
        result
            .model_output
            .contains(&trogonai_harness_mcp::tool_image::MAX_RESULT_FRAME_BYTES.to_string())
    );
}
