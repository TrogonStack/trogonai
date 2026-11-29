use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedReply, ScriptedTransport};
use trogonai_harness_host::{NoEnvironment, Tracer};

use super::*;
use crate::access_policy::Target;
use crate::contract::McpTransport;
use crate::runtime::Access;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::published_tools::NoReservedToolNames;
use crate::server_runtime::server::NoLegacyUrlWaiters;
use crate::tool_subscription::ReaderFinish;

const ENDPOINT: &str = "https://example.test/mcp";

const HANDSHAKE: &str = r#"{"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{"listChanged":true}},"serverInfo":{"name":"docs server","version":"9.1"},"instructions":"ask about invoices"}}"#;

const CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":2,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

const REFUSAL: &str = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32601,"message":"no tools here"}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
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
    waiters: NoLegacyUrlWaiters,
    reserved: NoReservedToolNames,
    tracer: Tracer,
    limits: tools::Limits,
}

impl Harness {
    fn scripted(transport: ScriptedTransport) -> Self {
        Self {
            transport: Arc::new(transport),
            timer: FixedTimer::on(FixedClock::new()),
            waiters: NoLegacyUrlWaiters,
            reserved: NoReservedToolNames,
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

    fn handshake<'call>(&'call self, publication: &'call ToolPublication<'call>) -> LegacyHttpHandshake<'call> {
        LegacyHttpHandshake {
            publication,
            seams: PostSeams {
                http: self.transport.as_ref(),
                clock: self.timer.clock(),
                timer: &self.timer,
            },
            control: ConnectionControl::default(),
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
            requested_version: LegacyHttpVersion::V20250618,
        }
    }
}

#[test]
fn a_server_that_answers_the_older_handshake_is_left_ready_with_its_catalog() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(answered(HANDSHAKE))
            .answering(ScriptedReply::new(202))
            .answering(answered(CATALOG)),
    );
    let published = harness.publication();
    let mut server = remote();
    let mut claimed = HashSet::new();

    let subscription = block_on(connect_server_legacy_http(
        &mut server,
        &mut claimed,
        harness.handshake(&published),
        &mut HttpRequestIds::Server,
        &NeverFinished,
    ))
    .expect("the server answers every step");

    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(server.connection.negotiated_protocol_version, "2025-06-18");
    assert_eq!(server.connection.negotiated_server_name.as_deref(), Some("docs server"),);
    assert_eq!(server.connection.instructions.as_deref(), Some("ask about invoices"),);
    assert!(matches!(server.connection.transport, ServerTransport::LegacyHttp(_),));
    assert_eq!(claimed.len(), 1);
    assert!(subscription.is_some());
}

#[test]
fn the_handshake_and_the_listing_take_their_ids_in_turn() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(answered(HANDSHAKE))
            .answering(ScriptedReply::new(202))
            .answering(answered(CATALOG)),
    );
    let published = harness.publication();
    let mut server = remote();
    let mut claimed = HashSet::new();

    block_on(connect_server_legacy_http(
        &mut server,
        &mut claimed,
        harness.handshake(&published),
        &mut HttpRequestIds::Server,
        &NeverFinished,
    ))
    .expect("the server answers every step");

    assert_eq!(server.http_next_request_id, 3);
}

#[test]
fn a_server_that_wants_credentials_is_left_holding_the_challenge() {
    let harness = Harness::scripted(
        ScriptedTransport::new().answering(ScriptedReply::new(401).header("www-authenticate", "Bearer realm=\"docs\"")),
    );
    let published = harness.publication();
    let mut server = remote();
    let mut claimed = HashSet::new();

    let error = block_on(connect_server_legacy_http(
        &mut server,
        &mut claimed,
        harness.handshake(&published),
        &mut HttpRequestIds::Server,
        &NeverFinished,
    ))
    .expect_err("a refusal is not a handshake");

    assert!(matches!(
        error,
        LegacyHttpConnectError::Transport(LegacyError::McpAuthenticationRequired { .. }),
    ));
    assert!(server.has_challenge());
    assert!(claimed.is_empty());
}

#[test]
fn a_server_that_will_not_list_its_tools_leaves_nothing_connected() {
    let harness = Harness::scripted(
        ScriptedTransport::new()
            .answering(answered(HANDSHAKE))
            .answering(ScriptedReply::new(202))
            .answering(answered(REFUSAL)),
    );
    let published = harness.publication();
    let mut server = remote();
    let mut claimed = HashSet::new();

    let error = block_on(connect_server_legacy_http(
        &mut server,
        &mut claimed,
        harness.handshake(&published),
        &mut HttpRequestIds::Server,
        &NeverFinished,
    ))
    .expect_err("a refusal is not a catalog");

    assert!(matches!(error, LegacyHttpConnectError::Catalog(_)));
    assert!(matches!(server.connection.transport, ServerTransport::Detached,));
    assert!(server.connection.tool_catalog.tools.is_empty());
    assert!(claimed.is_empty());
}
