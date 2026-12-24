use futures_executor::block_on;
use trogonai_harness_host::memory::ScriptedChild;

use super::*;
use crate::server_runtime::catalog::{McpServerConfig, ServerCapabilities};
use crate::server_runtime::server::ServerTransport;
use crate::stdio_dispatcher::Dispatcher;
use crate::tool_subscription::{FinishReason, ReaderFinish};
use trogonai_harness_host::Command;

struct NeverFinished;

impl ReaderStatus for NeverFinished {
    fn reader_finish_reason(&self) -> Option<ReaderFinish> {
        None
    }
}

fn server(transport: McpTransport) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "docs".to_owned(),
        transport,
        ..McpServerConfig::default()
    });
    server.connection_generation = 7;
    server
}

fn attach_child(server: &mut McpServer) {
    let child = ScriptedChild::new();
    let dispatcher =
        block_on(Dispatcher::start(&child, Command::new("server"), 1, 64 * 1024)).expect("the scripted child starts");
    server.connection.transport = ServerTransport::Stdio(Box::new(dispatcher));
}

#[test]
fn a_server_that_announces_nothing_has_nothing_to_subscribe_to() {
    let mut server = server(McpTransport::Stdio);
    server.stdio_protocol = StdioProtocol::Modern;
    attach_child(&mut server);

    let started = create_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished)
        .expect("nothing to ask for is not a failure");

    assert!(started.is_none());
    assert_eq!(server.next_subscription_generation, 1);
}

#[test]
fn a_child_process_on_the_current_protocol_subscribes_under_a_request_id() {
    let mut server = server(McpTransport::Stdio);
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.tools_list_changed = true;
    attach_child(&mut server);

    let state = create_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished)
        .expect("the child is connected")
        .expect("a tool list that changes is worth subscribing to");

    assert_eq!(state.connection_generation(), 7);
    assert_eq!(state.identity().generation, 1);
    assert_eq!(state.identity().request_id, 0);
    assert_eq!(server.next_subscription_generation, 2);
}

#[test]
fn a_child_process_on_a_superseded_protocol_needs_no_request_id() {
    let mut server = server(McpTransport::Stdio);
    server.stdio_protocol = StdioProtocol::Legacy;
    server.connection.tools_list_changed = true;
    attach_child(&mut server);

    let state = create_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished)
        .expect("the child is connected")
        .expect("a tool list that changes is worth subscribing to");

    assert_eq!(state.identity().request_id, 0);
    assert_eq!(state.finish_reason(), FinishReason::Running);
}

#[test]
fn a_child_that_never_settled_on_a_protocol_has_nothing_to_subscribe_over() {
    let mut server = server(McpTransport::Stdio);
    server.connection.tools_list_changed = true;
    attach_child(&mut server);

    let error = create_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished)
        .expect_err("an unsettled protocol carries nothing");

    assert_eq!(error, SubscriptionError::ConnectionClosed);
    assert_eq!(server.next_subscription_generation, 2);
}

#[test]
fn resources_are_only_subscribed_to_when_the_server_takes_subscriptions() {
    let mut server = server(McpTransport::Stdio);
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.capabilities = ServerCapabilities {
        resources: true,
        resources_subscribe: false,
        ..ServerCapabilities::default()
    };
    attach_child(&mut server);

    let started = create_tool_subscription(
        &mut server,
        SubscriptionRequest {
            resource_subscriptions: &["file:///a"],
            elicitation_url_supported: false,
        },
        &NeverFinished,
    )
    .expect("a server that takes no subscriptions is not a broken one");

    assert!(started.is_none());
}

#[test]
fn a_server_that_takes_subscriptions_keeps_the_resources_it_was_given() {
    let mut server = server(McpTransport::Stdio);
    server.stdio_protocol = StdioProtocol::Modern;
    server.connection.capabilities = ServerCapabilities {
        resources: true,
        resources_subscribe: true,
        ..ServerCapabilities::default()
    };
    attach_child(&mut server);

    let state = create_tool_subscription(
        &mut server,
        SubscriptionRequest {
            resource_subscriptions: &["file:///a"],
            elicitation_url_supported: false,
        },
        &NeverFinished,
    )
    .expect("the child is connected")
    .expect("a resource to watch is worth subscribing to");

    assert!(state.subscribes_to_resource("file:///a"));
    assert!(!state.subscribes_to_resource("file:///b"));
}

#[test]
fn only_the_revision_that_delivers_url_completions_subscribes_to_them() {
    let mut server = server(McpTransport::Http);
    server.connection.negotiated_protocol_version = "2025-06-18".to_owned();

    let started = create_tool_subscription(
        &mut server,
        SubscriptionRequest {
            resource_subscriptions: &[],
            elicitation_url_supported: true,
        },
        &NeverFinished,
    )
    .expect("a revision without URL completions is not a broken one");

    assert!(started.is_none());
}

#[test]
fn a_remote_on_the_current_protocol_subscribes_under_its_own_counter() {
    let mut server = server(McpTransport::Http);
    server.connection.negotiated_protocol_version = MODERN_PROTOCOL_VERSION.to_owned();
    server.connection.tools_list_changed = true;

    let state = create_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished)
        .expect("a remote needs no transport to reserve an id")
        .expect("a tool list that changes is worth subscribing to");

    assert_eq!(state.identity().request_id, 1);
    assert_eq!(server.http_next_request_id, 2);
}

#[test]
fn a_remote_on_a_superseded_protocol_needs_a_client_to_subscribe_over() {
    let mut server = server(McpTransport::Http);
    server.connection.negotiated_protocol_version = "2025-06-18".to_owned();
    server.connection.tools_list_changed = true;

    let error = create_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished)
        .expect_err("there is no client to subscribe over");

    assert_eq!(error, SubscriptionError::ConnectionClosed);
}

#[test]
fn an_event_stream_that_is_not_connected_has_nothing_to_subscribe_over() {
    let mut server = server(McpTransport::Sse);
    server.connection.tools_list_changed = true;

    let error = create_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished)
        .expect_err("there is no stream to subscribe over");

    assert_eq!(error, SubscriptionError::ConnectionClosed);
}

#[test]
fn starting_a_subscription_says_on_the_server_that_one_is_watching() {
    let tracer = Tracer::disabled();
    let mut server = server(McpTransport::Http);
    server.connection.negotiated_protocol_version = MODERN_PROTOCOL_VERSION.to_owned();
    server.connection.tools_list_changed = true;

    let state = start_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished, &tracer)
        .expect("the remote can be subscribed to")
        .expect("a tool list that changes is worth subscribing to");

    assert!(server.connection.subscription.present);
    assert_eq!(state.identity().generation, 1);
}

#[test]
fn a_server_already_being_watched_is_left_alone() {
    let tracer = Tracer::disabled();
    let mut server = server(McpTransport::Http);
    server.connection.negotiated_protocol_version = MODERN_PROTOCOL_VERSION.to_owned();
    server.connection.tools_list_changed = true;
    server.connection.subscription.present = true;

    let started = start_tool_subscription(&mut server, SubscriptionRequest::default(), &NeverFinished, &tracer)
        .expect("a second start is not a failure");

    assert!(started.is_none());
    assert_eq!(server.next_subscription_generation, 1);
}
