use std::collections::VecDeque;
use std::sync::Mutex;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, OfflineTransport, ScriptedChild};
use trogonai_harness_host::{Attached, ProcessError, Tracer};

use super::*;
use crate::contract::McpTransport;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::published_tools::NoReservedToolNames;
use crate::tool_subscription::ReaderFinish;

const ACCEPTED_2025_11: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"docs server","version":"9.1"},"instructions":"ask about invoices"}}"#;

const ACCEPTED_2024_11: &str =
    r#"{"jsonrpc":"2.0","id":0,"result":{"protocolVersion":"2024-11-05","capabilities":{}}}"#;

const REFUSED_NAMING_OLDER: &str = r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32022,"message":"no","data":{"requested":"2025-11-25","supported":["2024-11-05"]}}}"#;

const CATALOG: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

/// A host that starts a fresh child for every offer.
///
/// One [`ScriptedChild`] cannot stand in for two runs: taking a connection
/// down closes the child's input, and the same child started again would
/// refuse the next offer's bytes rather than answer them.
struct Runs {
    scripts: Mutex<VecDeque<ScriptedChild>>,
    started: Mutex<Vec<ScriptedChild>>,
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
            started: Mutex::new(Vec::new()),
        }
    }

    fn started(&self) -> Vec<ScriptedChild> {
        self.started.lock().expect("no test holds this twice").clone()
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
        self.started
            .lock()
            .expect("no test holds this twice")
            .push(child.clone());
        child.attach(command).await
    }
}

fn server() -> McpServer {
    McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    })
}

fn publication<'call>(reserved: &'call NoReservedToolNames, tracer: &'call Tracer) -> ToolPublication<'call> {
    ToolPublication {
        server_name: "docs",
        server_instructions: None,
        transport: McpTransport::Stdio,
        protocol: StdioProtocol::Modern,
        reserved,
        tracer,
    }
}

fn handshake<'call>(
    child: &'call Runs,
    command: &'call Command,
    published: &'call ToolPublication<'call>,
    http: &'call OfflineTransport,
    timer: &'call FixedTimer,
    limits: &'call tools::Limits,
) -> LegacyHandshake<'call> {
    LegacyHandshake {
        attach: child,
        environment: &trogonai_harness_host::env::NoEnvironment,
        command,
        publication: published,
        post: PostSeams {
            http,
            clock: timer.clock(),
            timer,
        },
        control: ConnectionControl::default(),
        app_version: "1.2.3",
        limits,
        elicitation: Capabilities::default(),
        initial_version: LegacyStdioVersion::V20251125,
    }
}

#[test]
fn the_first_revision_a_server_accepts_is_the_one_it_is_talked_to_on() {
    let child = Runs::answering(&[&[ACCEPTED_2025_11, CATALOG]]);
    let command = Command::new("server");
    let reserved = NoReservedToolNames;
    let tracer = Tracer::disabled();
    let published = publication(&reserved, &tracer);
    let http = OfflineTransport;
    let timer = FixedTimer::on(FixedClock::new());
    let limits = tools::Limits::default();
    let mut server = server();
    let mut claimed = HashSet::new();

    let subscription = block_on(connect_server_legacy(
        &mut server,
        &mut claimed,
        handshake(&child, &command, &published, &http, &timer, &limits),
        &NeverFinished,
    ))
    .expect("the server accepts the first offer");

    assert!(subscription.is_none());
    assert_eq!(server.stdio_protocol, StdioProtocol::Legacy);
    assert_eq!(server.connection.negotiated_protocol_version, "2025-11-25");
    assert_eq!(server.connection.negotiated_server_name.as_deref(), Some("docs server"));
    assert_eq!(server.connection.instructions.as_deref(), Some("ask about invoices"));
    assert_eq!(server.state, ServerState::Ready);
    assert_eq!(claimed.len(), 1);
    assert_eq!(server.next_generation, 2);
}

#[test]
fn a_server_is_told_the_handshake_is_complete() {
    let child = Runs::answering(&[&[ACCEPTED_2025_11, CATALOG]]);
    let command = Command::new("server");
    let reserved = NoReservedToolNames;
    let tracer = Tracer::disabled();
    let published = publication(&reserved, &tracer);
    let http = OfflineTransport;
    let timer = FixedTimer::on(FixedClock::new());
    let limits = tools::Limits::default();
    let mut server = server();
    let mut claimed = HashSet::new();

    block_on(connect_server_legacy(
        &mut server,
        &mut claimed,
        handshake(&child, &command, &published, &http, &timer, &limits),
        &NeverFinished,
    ))
    .expect("the server accepts the first offer");

    let started = child.started();
    let written: Vec<String> = started
        .first()
        .expect("one child was started")
        .written()
        .into_iter()
        .map(|bytes| String::from_utf8(bytes).expect("trogonai-agent writes text"))
        .collect();
    assert!(
        written.iter().any(|frame| frame.contains("notifications/initialized")),
        "the handshake is finished by telling the server so: {written:?}"
    );
}

#[test]
fn a_refusal_that_names_an_older_revision_is_an_invitation_to_offer_it() {
    let child = Runs::answering(&[&[REFUSED_NAMING_OLDER], &[ACCEPTED_2024_11, CATALOG]]);
    let command = Command::new("server");
    let reserved = NoReservedToolNames;
    let tracer = Tracer::disabled();
    let published = publication(&reserved, &tracer);
    let http = OfflineTransport;
    let timer = FixedTimer::on(FixedClock::new());
    let limits = tools::Limits::default();
    let mut server = server();
    let mut claimed = HashSet::new();

    block_on(connect_server_legacy(
        &mut server,
        &mut claimed,
        handshake(&child, &command, &published, &http, &timer, &limits),
        &NeverFinished,
    ))
    .expect("the older revision is accepted");

    assert_eq!(server.connection.negotiated_protocol_version, "2024-11-05");
    assert_eq!(server.next_generation, 3);
}

#[test]
fn a_server_that_hangs_up_on_every_offer_leaves_nothing_connected() {
    let child = Runs::answering(&[]);
    let command = Command::new("server");
    let reserved = NoReservedToolNames;
    let tracer = Tracer::disabled();
    let published = publication(&reserved, &tracer);
    let http = OfflineTransport;
    let timer = FixedTimer::on(FixedClock::new());
    let limits = tools::Limits::default();
    let mut server = server();
    let mut claimed = HashSet::new();

    let error = block_on(connect_server_legacy(
        &mut server,
        &mut claimed,
        handshake(&child, &command, &published, &http, &timer, &limits),
        &NeverFinished,
    ))
    .expect_err("there is no revision left to offer");

    assert!(matches!(error, LegacyConnectError::InitFailed));
    assert_eq!(server.state, ServerState::Failed);
    assert_eq!(server.next_generation, 5);
}
