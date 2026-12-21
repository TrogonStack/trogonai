use std::sync::Arc;
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{
    FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedReply, ScriptedTransport,
};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, NoEnvironment, SecretStore, Timer, Tracer};

use super::*;
use crate::access_policy::Target;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::published_tools::NoReservedToolNames;
use crate::server_runtime::server::{NoLegacyUrlWaiters, ServerTransport};
use crate::tool_subscription::ReaderFinish;

const ENDPOINT: &str = "https://example.test/mcp";

const MODERN_CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

const LEGACY_HANDSHAKE: &str = r#"{"jsonrpc":"2.0","id":2,"result":{"protocolVersion":"2025-11-25","capabilities":{},"serverInfo":{"name":"old server","version":"1.0"}}}"#;

const LEGACY_CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":3,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

fn described(versions: &str) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":1,"result":{{"resultType":"complete","supportedVersions":[{versions}],"capabilities":{{"tools":{{"listChanged":false}}}},"serverInfo":{{"name":"docs server","version":"9.1"}},"instructions":"ask about invoices"}}}}"#
    )
}

fn answered(body: &str) -> ScriptedReply {
    ScriptedReply::new(200)
        .header("content-type", "application/json")
        .body(body.as_bytes())
}

fn remote() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Http,
        url: Some(ENDPOINT.to_owned()),
        ..McpServerConfig::default()
    })
}

struct Harness {
    transport: Arc<ScriptedTransport>,
    timer: FixedTimer,
    authorizer: Authorizer,
    store: CredentialStore,
    cancel: CancelToken,
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    tracer: Tracer,
    limits: tools::Limits,
}

impl Harness {
    fn scripted(transport: ScriptedTransport) -> Self {
        let transport = Arc::new(transport);
        let clock = FixedClock::new();
        let home = MemoryPrivateDir::new();
        Self {
            authorizer: Authorizer::new(
                Arc::clone(&transport) as Arc<dyn HttpTransport>,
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
            transport,
            timer: FixedTimer::on(clock),
            cancel: CancelToken::default(),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
            tracer: Tracer::disabled(),
            limits: tools::Limits::default(),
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

    fn publication(&self) -> ToolPublication<'_> {
        ToolPublication {
            server_name: "docs",
            server_instructions: None,
            transport: McpTransport::Http,
            protocol: StdioProtocol::Unselected,
            reserved: &self.reserved,
            tracer: &self.tracer,
        }
    }

    fn handshake<'call>(
        &'call self,
        publication: &'call ToolPublication<'call>,
        lifecycle: &'call CredentialLifecycle<'call>,
    ) -> HttpHandshake<'call> {
        HttpHandshake {
            publication,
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
            environment: &NoEnvironment,
            app_version: "1.2.3",
            limits: &self.limits,
            elicitation: Capabilities::default(),
        }
    }
}

#[test]
fn a_server_that_describes_itself_is_talked_to_as_it_stands() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(answered(&described(&format!("\"{MODERN_PROTOCOL_VERSION}\""))))
            .answering(answered(MODERN_CATALOG)),
    );
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = remote();
    let mut claimed = HashSet::new();

    let subscription = block_on(connect_server_http(
        &mut server,
        &mut claimed,
        harness.handshake(&published, &lifecycle),
        &NeverFinished,
    ))
    .expect("the server describes itself and lists its tools");

    assert!(subscription.is_none());
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.connection.negotiated_protocol_version, MODERN_PROTOCOL_VERSION,);
    assert_eq!(server.connection.instructions.as_deref(), Some("ask about invoices"),);
    assert_eq!(claimed.len(), 1);
    assert_eq!(server.http_next_request_id, 3);
}

#[test]
fn a_server_with_nothing_at_the_address_is_started_again_as_an_older_client() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(ScriptedReply::new(404))
            .answering(answered(LEGACY_HANDSHAKE))
            .answering(ScriptedReply::new(202))
            .answering(answered(LEGACY_CATALOG)),
    );
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = remote();
    let mut claimed = HashSet::new();

    block_on(connect_server_http(
        &mut server,
        &mut claimed,
        harness.handshake(&published, &lifecycle),
        &NeverFinished,
    ))
    .expect("the older handshake is answered");

    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.connection.negotiated_protocol_version, "2025-11-25");
    assert!(matches!(server.connection.transport, ServerTransport::LegacyHttp(_),));
    assert_eq!(server.http_next_request_id, 4);
}

#[test]
fn a_python_sdk_server_refusing_discovery_is_started_again_as_an_older_client() {
    // The Python MCP SDK (and FastMCP on top of it) refuses an unknown,
    // session-less request with a 400 whose id is the string "server-error".
    let refusal = ScriptedReply::new(400).header("content-type", "application/json").body(
        br#"{"jsonrpc":"2.0","id":"server-error","error":{"code":-32600,"message":"Bad Request: Missing session ID"}}"#,
    );
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(refusal)
            .answering(answered(LEGACY_HANDSHAKE))
            .answering(ScriptedReply::new(202))
            .answering(answered(LEGACY_CATALOG)),
    );
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = remote();
    let mut claimed = HashSet::new();

    block_on(connect_server_http(
        &mut server,
        &mut claimed,
        harness.handshake(&published, &lifecycle),
        &NeverFinished,
    ))
    .expect("the older handshake is answered");

    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.connection.negotiated_protocol_version, "2025-11-25");
    assert!(matches!(server.connection.transport, ServerTransport::LegacyHttp(_),));
    assert_eq!(claimed.len(), 1);
}

#[test]
fn a_server_that_offers_nothing_trogonai_speaks_is_a_failed_server() {
    let harness = Harness::scripted(ScriptedTransport::new().answering(answered(&described("\"1999-01-01\""))));
    let published = harness.publication();
    let lifecycle = harness.lifecycle();
    let mut server = remote();
    let mut claimed = HashSet::new();

    let error = block_on(connect_server_http(
        &mut server,
        &mut claimed,
        harness.handshake(&published, &lifecycle),
        &NeverFinished,
    ))
    .expect_err("nothing on offer can be spoken");

    assert!(matches!(error, HttpConnectError::UnsupportedProtocolVersion,));
    assert_eq!(server.state, ServerState::Failed);
    assert!(claimed.is_empty());
    assert!(server.connection.tool_catalog.tools.is_empty());
}
