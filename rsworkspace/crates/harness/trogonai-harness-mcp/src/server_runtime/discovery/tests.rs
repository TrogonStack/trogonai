use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, ScriptedChild};
use trogonai_harness_host::{Command, Tracer};

use super::*;
use crate::contract::McpTransport;
use crate::protocol_negotiation::Protocol as StdioProtocol;
use crate::server_runtime::catalog::{McpServerConfig, ServerState};
use crate::server_runtime::published_tools::NoReservedToolNames;
use crate::server_runtime::server::ServerTransport;
use crate::stdio_dispatcher::Dispatcher;
use crate::tool_subscription::ReaderFinish;

const FIRST_PAGE: &str = r#"{"jsonrpc":"2.0","id":0,"result":{"tools":[{"name":"write","inputSchema":{"type":"object"}}],"nextCursor":"r-page"}}"#;

const LAST_PAGE: &str =
    r#"{"jsonrpc":"2.0","id":1,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

const ONLY_PAGE: &str =
    r#"{"jsonrpc":"2.0","id":0,"result":{"tools":[{"name":"read","inputSchema":{"type":"object"}}]}}"#;

const REFUSAL: &str = r#"{"jsonrpc":"2.0","id":0,"error":{"code":-32601,"message":"no tools here"}}"#;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

fn connected(pages: &[&str]) -> McpServer {
    let mut child = ScriptedChild::new();
    for page in pages {
        child = child.saying(format!("{page}\n"));
    }
    let dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 64 * 1024)).expect("the scripted child starts");
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
    server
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

#[test]
fn a_catalog_read_over_two_pages_leaves_the_server_ready() {
    let timer = FixedTimer::on(FixedClock::new());
    let reserved = NoReservedToolNames;
    let tracer = Tracer::disabled();
    let published = publication(&reserved, &tracer);
    let mut server = connected(&[FIRST_PAGE, LAST_PAGE]);
    let mut claimed = HashSet::new();
    let limits = tools::Limits::default();

    let subscription = block_on(discover_server_tools(
        &mut server,
        &mut claimed,
        ToolDiscovery {
            publication: &published,
            seams: DispatcherSeams {
                clock: timer.clock(),
                timer: &timer,
            },
            control: ConnectionControl::default(),
            app_version: "1.2.3",
            limits: &limits,
        },
        &NeverFinished,
    ))
    .expect("both pages are answered");

    assert!(subscription.is_none());
    assert_eq!(server.state, ServerState::Ready);
    let mut names: Vec<&str> = server
        .connection
        .tool_catalog
        .tools
        .iter()
        .map(|tool| tool.original_name.as_str())
        .collect();
    names.sort_unstable();
    assert_eq!(names, ["read", "write"]);
    assert_eq!(claimed.len(), 2);
    assert_eq!(server.connection.last_successful_discovery_ms, Some(0));
}

#[test]
fn a_server_that_announces_changes_is_left_watching_itself() {
    let timer = FixedTimer::on(FixedClock::new());
    let reserved = NoReservedToolNames;
    let tracer = Tracer::disabled();
    let published = publication(&reserved, &tracer);
    let mut server = connected(&[ONLY_PAGE]);
    server.connection.tools_list_changed = true;
    let mut claimed = HashSet::new();
    let limits = tools::Limits::default();

    let subscription = block_on(discover_server_tools(
        &mut server,
        &mut claimed,
        ToolDiscovery {
            publication: &published,
            seams: DispatcherSeams {
                clock: timer.clock(),
                timer: &timer,
            },
            control: ConnectionControl::default(),
            app_version: "1.2.3",
            limits: &limits,
        },
        &NeverFinished,
    ))
    .expect("the one page is answered");

    assert!(subscription.is_some());
    assert!(server.connection.subscription.present);
}

#[test]
fn a_server_that_will_not_list_its_tools_is_a_failed_server() {
    let timer = FixedTimer::on(FixedClock::new());
    let reserved = NoReservedToolNames;
    let tracer = Tracer::disabled();
    let published = publication(&reserved, &tracer);
    let mut server = connected(&[REFUSAL]);
    let mut claimed = HashSet::new();
    let limits = tools::Limits::default();

    let error = block_on(discover_server_tools(
        &mut server,
        &mut claimed,
        ToolDiscovery {
            publication: &published,
            seams: DispatcherSeams {
                clock: timer.clock(),
                timer: &timer,
            },
            control: ConnectionControl::default(),
            app_version: "1.2.3",
            limits: &limits,
        },
        &NeverFinished,
    ))
    .expect_err("a refusal is not a catalog");

    assert!(matches!(error, DiscoveryError::Page(_)));
    assert!(server.connection.tool_catalog.tools.is_empty());
    assert!(claimed.is_empty());
}

#[test]
fn a_child_that_is_gone_has_no_catalog_to_discover() {
    let timer = FixedTimer::on(FixedClock::new());
    let reserved = NoReservedToolNames;
    let tracer = Tracer::disabled();
    let published = publication(&reserved, &tracer);
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport: McpTransport::Stdio,
        ..McpServerConfig::default()
    });
    let mut claimed = HashSet::new();
    let limits = tools::Limits::default();

    let error = block_on(discover_server_tools(
        &mut server,
        &mut claimed,
        ToolDiscovery {
            publication: &published,
            seams: DispatcherSeams {
                clock: timer.clock(),
                timer: &timer,
            },
            control: ConnectionControl::default(),
            app_version: "1.2.3",
            limits: &limits,
        },
        &NeverFinished,
    ))
    .expect_err("there is no child to ask");

    assert!(matches!(error, DiscoveryError::Failed));
}
