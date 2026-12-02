use std::sync::Arc;
use std::time::Duration;

use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedChild, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer, Tracer};
use trogonai_harness_mcp::auth_effects::AuthEffectAccess;
use trogonai_harness_mcp::authorization::Authorizer;
use trogonai_harness_mcp::credential_store::CredentialStore;
use trogonai_harness_mcp::elicitation::Capabilities;
use trogonai_harness_mcp::feature_cache::{CacheScope, Freshness, SnapshotMetadata};
use trogonai_harness_mcp::protocol_negotiation::Protocol as StdioProtocol;
use trogonai_harness_mcp::runtime::Access;
use trogonai_harness_mcp::server_runtime::McpTool;
use trogonai_harness_mcp::server_runtime::catalog::McpServerConfig;
use trogonai_harness_mcp::server_runtime::catalog::ServerState;
use trogonai_harness_mcp::server_runtime::catalog_store::tools_cache_key;
use trogonai_harness_mcp::server_runtime::connect::BareProtocolDiagnostic;
use trogonai_harness_mcp::server_runtime::credential_lifecycle::CredentialLifecycle;
use trogonai_harness_mcp::server_runtime::digest::auth_identity_for_headers;
use trogonai_harness_mcp::server_runtime::published_tools::{NoReservedToolNames, ToolPublication};
use trogonai_harness_mcp::server_runtime::server::{McpServer, NoLegacyUrlWaiters};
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

struct NobodyWaits;

#[async_trait::async_trait(?Send)]
impl LegacyUrlToolAsk for NobodyWaits {
    async fn ask(&mut self, _interaction: &Interaction<'_>) -> Result<LegacyUrlRetryDecision, InteractionError> {
        Ok(LegacyUrlRetryDecision::Declined)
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
    fn silent() -> Self {
        Self {
            transport: Arc::new(ScriptedTransport::new().answering(ScriptedReply::new(200))),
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

fn tool(input_schema_json: &str) -> McpTool {
    McpTool {
        server_name: "docs".to_owned(),
        original_name: "read".to_owned(),
        prefixed_name: "mcp__docs__read".to_owned(),
        title: None,
        description: String::new(),
        input_schema_json: input_schema_json.to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: None,
        metadata_json: None,
        tags: Vec::new(),
        search_text: "read".to_owned(),
        server_instructions: None,
    }
}

fn published(tools: Vec<McpTool>) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    });
    server.state = ServerState::Ready;
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.tools = tools;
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

fn run<'call, 'reader>(
    connect: ServerConnect<'call>,
    reader: &'reader NeverFinished,
    arguments_json: &'call str,
    discovering: bool,
) -> ToolRun<'call, 'reader> {
    ToolRun {
        connect,
        reader,
        arguments_json,
        limit: OutputLimit::DEFAULT,
        retiring: None,
        host: None,
        runtime: RuntimeStatus {
            discovering,
            retiring: false,
            legacy_url_generation: 1,
        },
        catalog_invalidated: false,
        options: CallOptions {
            requests: None,
            cancel_flag: None,
            progress: None,
            input_responder: None,
            continuation: None,
            access: trogonai_harness_mcp::runtime::Access::Unrestricted,
            meta: trogonai_harness_mcp::runtime::CallMeta::default(),
        },
    }
}

#[test]
fn nothing_is_called_while_the_servers_are_still_being_discovered() {
    let harness = Harness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let mut watched = vec![WatchedServer {
        server: published(vec![tool("{}")]),
        subscription: None,
    }];

    let answer = futures_executor::block_on(call_tool_by_name(
        &mut watched,
        "mcp__docs__read",
        &mut HashSet::new(),
        run(connect, &reader, "{}", true),
        &mut NobodyWaits,
    ))
    .expect("discovery is not a failure");

    assert!(answer.is_none());
}

#[test]
fn a_name_nothing_publishes_is_not_a_call() {
    let harness = Harness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let mut watched = vec![WatchedServer {
        server: published(Vec::new()),
        subscription: None,
    }];

    let answer = futures_executor::block_on(call_tool_by_name(
        &mut watched,
        "mcp__docs__read",
        &mut HashSet::new(),
        run(connect, &reader, "{}", false),
        &mut NobodyWaits,
    ))
    .expect("a name nobody publishes is not a failure");

    assert!(answer.is_none());
}

#[test]
fn arguments_that_fail_the_wire_boundary_are_never_sent() {
    let harness = Harness::silent();
    let authorizer = authorizer(&harness.transport);
    let store = credential_store(&harness.home);
    let lifecycle = lifecycle(&authorizer, &store, &harness);
    let publication = harness.publication();
    let connect = harness.connect(&publication, &lifecycle);
    let reader = NeverFinished;
    let schema = r#"{"type":"object","properties":{"path":{"type":"string"}},"required":["path"]}"#;
    let mut watched = vec![WatchedServer {
        server: published(vec![tool(schema)]),
        subscription: None,
    }];

    let refusal = futures_executor::block_on(call_tool_by_name(
        &mut watched,
        "mcp__docs__read",
        &mut HashSet::new(),
        run(connect, &reader, "[]", false),
        &mut NobodyWaits,
    ))
    .expect_err("non-object arguments are not sent");

    assert!(matches!(refusal, ToolRunError::InvalidToolArguments));
}
