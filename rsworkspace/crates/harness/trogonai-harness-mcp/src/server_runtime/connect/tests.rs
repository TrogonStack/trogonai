use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, OfflineTransport, ScriptedChild, ScriptedReply,
    ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{
    Attached, CancelToken, Clock, HttpTransport, NoEnvironment, ProcessError, SecretStore, Timer, Tracer,
};

use super::*;
use crate::access_policy::Target;
use crate::authorization::Authorizer;
use crate::credential_store::CredentialStore;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::published_tools::NoReservedToolNames;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::tool_subscription::ReaderFinish;

const DESCRIBED_MODERN: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"},"instructions":"ask about invoices"}}"#;

const DESCRIBED_OLDER: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["2024-11-05"],"capabilities":{}}}"#;

const DESCRIBED_NOTHING_TROGONAI_SPEAKS: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"resultType":"complete","supportedVersions":["1999-01-01"],"capabilities":{}}}"#;

const REFUSED_AS_MODERN: &str =
    r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32021,"message":"tools capability required"}}"#;

const ACCEPTED_2024_11: &str =
    r#"{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}"#;

const CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

const REMOTE_DESCRIBED: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"resultType":"complete","supportedVersions":["2026-07-28"],"capabilities":{}}}"#;

const REMOTE_CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

/// A host that starts a fresh child for every attempt.
struct Runs {
    scripts: Mutex<VecDeque<ScriptedChild>>,
}

impl Runs {
    fn answering(frames: &[&[&str]]) -> Self {
        let scripts = frames
            .iter()
            .map(|run| {
                let mut child = ScriptedChild::new();
                for frame in *run {
                    child = child.saying(format!("{frame}\n"));
                }
                child
            })
            .collect();
        Self {
            scripts: Mutex::new(scripts),
        }
    }
}

#[async_trait::async_trait]
impl ProcessAttach for Runs {
    async fn attach(&self, command: Command) -> Result<Attached, ProcessError> {
        let child = self
            .scripts
            .lock()
            .expect("no test holds this twice")
            .pop_front()
            .unwrap_or_default();
        child.attach(command).await
    }
}

struct Harness {
    http: Arc<dyn HttpTransport>,
    timer: FixedTimer,
    authorizer: Authorizer,
    store: CredentialStore,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    tracer: Tracer,
    limits: tools::Limits,
    diagnostic: BareProtocolDiagnostic,
}

impl Harness {
    fn over(http: Arc<dyn HttpTransport>) -> Self {
        let clock = FixedClock::new();
        let home = MemoryPrivateDir::new();
        Self {
            authorizer: Authorizer::new(
                Arc::clone(&http),
                Arc::new(clock.clone()) as Arc<dyn Clock>,
                Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
                Arc::new(FixedEntropy::repeating([7])),
            ),
            store: CredentialStore::new(
                PrivateStore::new(home as Arc<dyn PrivateDirHandle>),
                Arc::new(MemorySecretStore::new().disabled()) as Arc<dyn SecretStore>,
                Arc::new(clock.clone()) as Arc<dyn Clock>,
                Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
            ),
            http,
            timer: FixedTimer::on(clock),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
            diagnostic: BareProtocolDiagnostic,
        }
    }

    fn offline() -> Self {
        Self::over(Arc::new(OfflineTransport) as Arc<dyn HttpTransport>)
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

    fn publication(&self, transport: McpTransport) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport,
            protocol: StdioProtocol::Unselected,
            reserved: &self.reserved,
            tracer: &self.tracer,
        }
    }

    fn connect<'call>(
        &'call self,
        publication: &'call ToolPublication<'call>,
        lifecycle: &'call CredentialLifecycle<'call>,
        attach: &'call dyn ProcessAttach,
    ) -> ServerConnect<'call> {
        ServerConnect {
            publication,
            attach,
            seams: PostSeams {
                http: self.http.as_ref(),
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

fn child_server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        command: Some("server".to_owned()),
        ..McpServerConfig::default()
    })
}

fn remote_server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some("https://example.test/mcp".to_owned()),
        ..McpServerConfig::default()
    })
}

#[test]
fn a_child_that_speaks_the_current_revision_is_talked_to_on_it() {
    let runs = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let published = harness.publication(McpTransport::Stdio);
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    block_on(connect_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs),
        &NeverFinished,
    ))
    .expect("the child describes itself and lists its tools");

    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.stdio_protocol, StdioProtocol::Modern);
    assert_eq!(server.connection.negotiated_protocol_version, MODERN_PROTOCOL_VERSION,);
    assert_eq!(server.connection.instructions.as_deref(), Some("ask about invoices"),);
    assert_eq!(claimed.len(), 1);
}

#[test]
fn a_child_that_names_only_older_revisions_is_started_again_and_offered_one() {
    let runs = Runs::answering(&[&[DESCRIBED_OLDER], &[ACCEPTED_2024_11, CATALOG]]);
    let harness = Harness::offline();
    let published = harness.publication(McpTransport::Stdio);
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    block_on(connect_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs),
        &NeverFinished,
    ))
    .expect("the second offer is accepted");

    assert_eq!(server.stdio_protocol, StdioProtocol::Legacy);
    assert_eq!(server.connection.negotiated_protocol_version, "2024-11-05");
    assert_eq!(claimed.len(), 1);
}

#[test]
fn a_child_that_never_answers_the_question_is_taken_for_an_older_one() {
    let runs = Runs::answering(&[&[], &[ACCEPTED_2024_11, CATALOG]]);
    let harness = Harness::offline();
    let published = harness.publication(McpTransport::Stdio);
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    block_on(connect_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs),
        &NeverFinished,
    ))
    .expect("the older offer is accepted");

    assert_eq!(server.connection.negotiated_protocol_version, "2024-11-05");
    assert_eq!(claimed.len(), 1);
}

#[test]
fn a_child_that_names_nothing_trogonai_speaks_is_left_holding_the_reason() {
    let runs = Runs::answering(&[&[DESCRIBED_NOTHING_TROGONAI_SPEAKS]]);
    let harness = Harness::offline();
    let published = harness.publication(McpTransport::Stdio);
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    let error = block_on(connect_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs),
        &NeverFinished,
    ))
    .expect_err("nothing on offer can be spoken");

    assert!(matches!(error, ConnectError::UnsupportedProtocolVersion));
    assert_eq!(server.state, ServerState::Disconnected);
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some("MCP server does not support protocol version 2026-07-28"),
    );
    assert!(claimed.is_empty());
}

#[test]
fn a_modern_refusal_is_left_on_the_server_as_the_renderer_wrote_it() {
    let runs = Runs::answering(&[&[REFUSED_AS_MODERN]]);
    let harness = Harness::offline();
    let published = harness.publication(McpTransport::Stdio);
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    let error = block_on(connect_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs),
        &NeverFinished,
    ))
    .expect_err("a refusal from a modern server is a failure");

    assert!(matches!(error, ConnectError::ProtocolError(_)));
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some("MCP protocol error -32021: tools capability required"),
    );
}

#[test]
fn a_server_reached_over_http_is_connected_to_over_http() {
    let runs = Runs::answering(&[]);
    let harness = Harness::over(Arc::new(
        ScriptedTransport::new()
            .answering(
                ScriptedReply::new(200)
                    .header("content-type", "application/json")
                    .body(REMOTE_DESCRIBED.as_bytes()),
            )
            .answering(
                ScriptedReply::new(200)
                    .header("content-type", "application/json")
                    .body(REMOTE_CATALOG.as_bytes()),
            ),
    ) as Arc<dyn HttpTransport>);
    let published = harness.publication(McpTransport::Http);
    let lifecycle = harness.lifecycle();
    let mut server = remote_server();
    let mut claimed = HashSet::new();

    block_on(connect_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs),
        &NeverFinished,
    ))
    .expect("the remote server describes itself and lists its tools");

    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.connection.negotiated_protocol_version, MODERN_PROTOCOL_VERSION,);
    assert_eq!(claimed.len(), 1);
}

#[test]
fn a_child_that_prints_a_banner_instead_of_json_leaves_it_as_rejected_output() {
    let runs = Runs::answering(&[&["server starting up, please wait"]]);
    let harness = Harness::offline();
    let published = harness.publication(McpTransport::Stdio);
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    let mut claimed = HashSet::new();

    block_on(connect_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs),
        &NeverFinished,
    ))
    .expect_err("a banner line is not a JSON-RPC frame");

    let message = server
        .connection
        .last_error
        .as_deref()
        .expect("the attempt is left holding why it failed");
    assert!(message.contains("rejected output: server starting up"), "{message}");
}

#[test]
fn what_the_last_attempt_left_behind_is_cleared_before_this_one() {
    let runs = Runs::answering(&[&[DESCRIBED_MODERN, CATALOG]]);
    let harness = Harness::offline();
    let published = harness.publication(McpTransport::Stdio);
    let lifecycle = harness.lifecycle();
    let mut server = child_server();
    server.connection.last_error = Some("the last attempt".to_owned());
    server.connection.instructions = Some("what it said last time".to_owned());
    let mut claimed = HashSet::new();

    block_on(connect_server(
        &mut server,
        &mut claimed,
        harness.connect(&published, &lifecycle, &runs),
        &NeverFinished,
    ))
    .expect("the child describes itself and lists its tools");

    assert_eq!(server.connection.last_error, None);
    assert_eq!(server.connection.instructions.as_deref(), Some("ask about invoices"),);
}
