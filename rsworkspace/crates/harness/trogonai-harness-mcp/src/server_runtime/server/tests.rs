use std::cell::RefCell;

use trogonai_harness_host::memory::{FixedClock, FixedTimer, OfflineTransport};

use super::*;
use crate::server_runtime::catalog::McpTool;

struct Waiters(RefCell<Vec<(String, u64)>>);

impl LegacyUrlWaiters for Waiters {
    fn cancel_for_server(&self, server_name: &str, connection_generation: u64) {
        self.0
            .borrow_mut()
            .push((server_name.to_owned(), connection_generation));
    }
}

fn server(name: &str) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: name.to_owned(),
        ..McpServerConfig::default()
    });
    server.connection_generation = 7;
    server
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
        search_text: String::new(),
        server_instructions: None,
    }
}

fn connected(server: &mut McpServer) {
    server.state = ServerState::Ready;
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.negotiated_protocol_version = "2025-06-18".to_owned();
    server.connection.negotiated_server_name = Some("docs-server".to_owned());
    server.connection.negotiated_server_version = Some("1.2.3".to_owned());
    server.connection.last_successful_discovery_ms = Some(1_700);
    server.connection.tools_list_changed = true;
    server.connection.instructions = Some("read the docs".to_owned());
    server.connection.tool_catalog.tools = vec![tool("search"), tool("fetch")];
    server.connection.tool_catalog.available = true;
    server.connection.features.resources.available = true;
    server.connection.features.prompts.available = true;
    server.connection.features.resource_templates.available = true;
    server.connection.resolved_authorization = Some(SecretBytes::from_text("Bearer opaque"));
    server.connection.resolved_headers = vec![HttpHeader {
        name: "x-api".to_owned(),
        value: "yes".to_owned(),
    }];
}

#[test]
fn a_fresh_server_is_configured_and_connected_to_nothing() {
    let server = server("docs");
    assert_eq!(server.state, ServerState::Disconnected);
    assert!(!server.connection.transport.is_connected());
    assert!(server.connection.transport.stdio().is_none());
    assert!(server.connection.transport.legacy_http().is_none());
    assert!(server.connection.transport.legacy_sse().is_none());
    assert!(!server.has_credentials());
    assert!(!server.has_challenge());
    assert_eq!(server.next_request_id, 1);
    assert_eq!(server.next_generation, 1);
    assert_eq!(server.next_subscription_generation, 1);
}

#[test]
fn what_a_server_said_about_itself_stops_being_true_when_it_is_detached() {
    let mut server = server("docs");
    connected(&mut server);

    let transport = server.detach_transport();

    assert!(!transport.is_connected());
    assert_eq!(server.state, ServerState::Disconnected);
    assert_eq!(server.stdio_protocol, StdioProtocol::Unselected);
    assert!(server.connection.negotiated_protocol_version.is_empty());
    assert!(server.connection.negotiated_server_name.is_none());
    assert!(server.connection.negotiated_server_version.is_none());
    assert!(!server.connection.tools_list_changed);
    assert_eq!(server.connection.capabilities, ServerCapabilities::default());
    assert_eq!(server.connection.tool_catalog.tools.len(), 2);
}

#[test]
fn detaching_a_connection_takes_everything_it_published_with_it() {
    let mut server = server("docs");
    connected(&mut server);

    let detached = server.detach();

    assert_eq!(detached.tool_catalog.tools.len(), 2);
    assert!(detached.resolved_authorization.is_some());
    assert_eq!(detached.resolved_headers.len(), 1);
    assert_eq!(detached.instructions.as_deref(), Some("read the docs"));
    assert!(server.connection.tool_catalog.tools.is_empty());
    assert!(server.connection.resolved_authorization.is_none());
    assert!(server.connection.instructions.is_none());
    assert_eq!(server.state, ServerState::Disconnected);
    assert_eq!(server.stdio_protocol, StdioProtocol::Unselected);
}

#[test]
fn a_published_connection_calls_off_whoever_was_waiting_on_it() {
    let mut server = server("docs");
    connected(&mut server);
    let waiters = Waiters(RefCell::new(Vec::new()));

    let detached = server.detach_published(&waiters);

    assert_eq!(detached.tool_catalog.tools.len(), 2);
    assert_eq!(waiters.0.borrow().as_slice(), [("docs".to_owned(), 7)]);
}

#[test]
fn a_failed_connection_leaves_behind_what_the_next_one_would_refetch() {
    let mut server = server("docs");
    connected(&mut server);

    let detached = server.detach_failed_keeping_feature_caches(&NoLegacyUrlWaiters);

    assert!(server.connection.features.resources.available);
    assert!(server.connection.features.resource_templates.available);
    assert!(server.connection.features.prompts.available);
    assert_eq!(server.stdio_protocol, StdioProtocol::Modern);
    assert_eq!(server.connection.negotiated_server_name.as_deref(), Some("docs-server"));
    assert_eq!(server.connection.last_successful_discovery_ms, Some(1_700));

    assert!(!detached.features.resources.available);
    assert!(!detached.features.prompts.available);
    assert!(detached.negotiated_server_name.is_none());
    assert!(detached.negotiated_protocol_version.is_empty());
    assert_eq!(detached.tool_catalog.tools.len(), 2);
    assert!(detached.resolved_authorization.is_some());
}

#[test]
fn a_failed_connection_does_not_leave_its_tools_behind() {
    let mut server = server("docs");
    connected(&mut server);

    let detached = server.detach_failed_keeping_feature_caches(&NoLegacyUrlWaiters);

    assert!(server.connection.tool_catalog.tools.is_empty());
    assert!(server.connection.tool_catalog.available);
    assert_eq!(detached.tool_catalog.tools.len(), 2);
}

#[test]
fn publishing_moves_the_attempt_onto_the_configured_server() {
    let mut published = server("docs");
    let mut attempt = server("docs");
    connected(&mut attempt);
    attempt.connection_generation = 9;
    attempt.catalog_generation = 4;
    attempt.next_request_id = 12;
    attempt.next_subscription_generation = 3;

    published.publish(&mut attempt);

    assert_eq!(published.state, ServerState::Ready);
    assert_eq!(published.stdio_protocol, StdioProtocol::Modern);
    assert_eq!(published.connection_generation, 9);
    assert_eq!(published.catalog_generation, 4);
    assert_eq!(published.next_request_id, 12);
    assert_eq!(published.next_subscription_generation, 3);
    assert_eq!(published.connection.tool_catalog.tools.len(), 2);
    assert!(attempt.connection.tool_catalog.tools.is_empty());
    assert_eq!(attempt.state, ServerState::Disconnected);
    assert_eq!(attempt.stdio_protocol, StdioProtocol::Unselected);
}

#[test]
fn a_catalog_that_goes_gives_back_the_names_it_was_claiming() {
    let mut server = server("docs");
    connected(&mut server);
    let mut claimed: HashSet<String> = ["docs__search", "docs__fetch", "notes__search"]
        .into_iter()
        .map(str::to_owned)
        .collect();

    server.retract_tool_names(&mut claimed);

    assert_eq!(claimed.len(), 1);
    assert!(claimed.contains("notes__search"));

    server.clear_tools();
    assert!(server.connection.tool_catalog.tools.is_empty());
}

#[test]
fn a_server_that_answered_forgets_why_it_last_did_not() {
    let mut server = server("docs");
    server.fail("the child would not start");
    assert_eq!(server.state, ServerState::Failed);
    assert_eq!(
        server.connection.last_error.as_deref(),
        Some("the child would not start")
    );

    server.ready(4_200);
    assert_eq!(server.state, ServerState::Ready);
    assert!(server.connection.last_error.is_none());
    assert_eq!(server.connection.last_successful_discovery_ms, Some(4_200));
}

#[test]
fn a_subscription_is_only_reported_while_there_is_one() {
    let mut server = server("docs");
    server.connection.subscription = SubscriptionObservation {
        present: true,
        acknowledged: true,
        ..SubscriptionObservation::default()
    };

    server.stop_subscription();

    assert_eq!(server.connection.subscription, SubscriptionObservation::default());
}

#[test]
fn disconnecting_a_server_that_was_never_connected_is_still_a_disconnect() {
    let http = OfflineTransport;
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let mut server = server("docs");
    connected(&mut server);

    futures_executor::block_on(server.disconnect(PostSeams {
        http: &http,
        clock: &clock,
        timer: &timer,
    }));

    assert_eq!(server.state, ServerState::Disconnected);
    assert_eq!(server.stdio_protocol, StdioProtocol::Unselected);
    assert!(!server.connection.transport.is_connected());
}

#[test]
fn retiring_nothing_is_allowed_either_way() {
    let http = OfflineTransport;
    let clock = FixedClock::new();
    let timer = FixedTimer::on(clock.clone());
    let seams = PostSeams {
        http: &http,
        clock: &clock,
        timer: &timer,
    };

    futures_executor::block_on(ServerTransport::Detached.retire(Shutdown::Graceful, seams));
    futures_executor::block_on(ServerConnection::default().retire(Shutdown::Forced, seams));
}
