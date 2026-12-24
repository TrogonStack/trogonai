use trogonai_harness_gateway::capability_cache::CatalogCapabilities;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_mcp::contract::ServerConfig;
use trogonai_harness_mcp::server_runtime::catalog::{DiscoveryState, ServerState};
use trogonai_harness_mcp::server_runtime::runtime::McpRuntime;
use trogonai_harness_mcp::server_runtime::server::McpServer;
use trogonai_harness_types::Role;

use super::*;
use crate::fixture::{active_session, server_state_writing};
use trogonai_harness_agent::context_contract::{GatheredContextSnapshot, GatheredContribution};

fn context() -> AcpContext<OfflineTransport> {
    let mut state = server_state_writing(crate::fixture::Collected::default());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(
        handles,
        crate::prompt::context::CapturedTurnPolicy::captured_from(&crate::prompt_seam::PromptRequest {
            input: Default::default(),
            id: None,
            params: None,
            mode: trogonai_harness_types::ModeId::new("inspect").expect("valid mode id"),
            permission_mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        }),
    )
}

#[test]
fn a_connection_that_does_not_gather_shows_the_static_seam_nothing() {
    let context = context();
    context.handles().connection.borrow_mut().context_enabled = false;

    assert_eq!("", static_project_context(context.handles()));
}

#[test]
fn a_connection_that_gathered_shows_the_static_seam_what_it_found() {
    let context = context();
    {
        let mut connection = context.handles().connection.borrow_mut();
        connection.context_enabled = true;
        connection.context_snapshot = GatheredContextSnapshot {
            contribution: Some(GatheredContribution {
                provider_id: "project_rules".to_owned(),
                content: "# House rules".to_owned(),
            }),
            ..GatheredContextSnapshot::default()
        };
    }

    assert_eq!("# House rules", static_project_context(context.handles()));
}

#[test]
fn appending_fixed_context_does_not_panic_on_a_fresh_connection() {
    let context = context();
    let mut messages = Vec::new();

    futures_executor::block_on(SurfaceContext::append_fixed(&context, &mut messages));
}

#[test]
fn appending_fixed_context_omits_the_catalog_for_a_session_that_never_had_a_server() {
    let context = context();
    let mut messages = Vec::new();

    futures_executor::block_on(SurfaceContext::append_fixed(&context, &mut messages));

    assert!(
        !messages.iter().any(|message| {
            message
                .content()
                .is_some_and(|content| content.contains("<mcp_servers>"))
        }),
        "a session with no MCP server is told nothing about MCP"
    );
}

#[test]
fn appending_fixed_context_shows_a_live_mcp_servers_catalog() {
    let context = context();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    let mut server = McpServer::configured(ServerConfig {
        name: "docs".to_owned(),
        ..ServerConfig::default()
    });
    server.state = ServerState::Ready;
    server.connection.tool_catalog.available = true;
    runtime.discovery = DiscoveryState::Complete;
    runtime.servers = vec![server];
    futures_executor::block_on(
        context
            .handles()
            .session
            .mcp
            .install(Some(crate::session_mcp::LiveMcp::unwatched(runtime))),
    );
    let mut messages = Vec::new();

    futures_executor::block_on(SurfaceContext::append_fixed(&context, &mut messages));

    assert!(messages.iter().any(|message| {
        message.role() == Role::System && message.content().is_some_and(|content| content.contains("docs"))
    }));
}

#[test]
fn appending_current_context_does_not_panic_on_a_fresh_connection() {
    let context = context();
    let mut messages = Vec::new();

    futures_executor::block_on(SurfaceContext::append_current(&context, &mut messages));
}

#[test]
fn capability_lookups_delegate_to_the_connections_own_resolver() {
    let context = context();
    let model = ModelId::new("gpt-4").expect("valid model id");

    let expected = CatalogCapabilities::new().available(&model);

    assert_eq!(expected, context.available(&model));
    assert_eq!(Ok(expected), context.resolve(&model));
}

#[test]
fn a_connection_with_no_subagent_store_prepares_no_parent_turn_context() {
    let context = context();

    let prepared = futures_executor::block_on(ParentTurnContext::prepare(&context));

    assert_eq!(None, prepared);
}

#[test]
fn acknowledging_with_no_subagent_store_is_a_quiet_no_op() {
    let context = context();

    futures_executor::block_on(ParentTurnContext::acknowledge(&context, &[]));
}

#[test]
fn a_connection_with_a_subagent_store_prepares_no_child_deliveries_yet() {
    let handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store();
    let context = turn_ctx(handles);

    let prepared = futures_executor::block_on(ParentTurnContext::prepare(&context));

    assert!(
        prepared.is_none(),
        "a fresh store has no child deliveries to project yet"
    );
}

fn turn_ctx(handles: crate::prompt_seam::PromptHandles<OfflineTransport>) -> AcpContext<OfflineTransport> {
    crate::prompt::subagent_test_support::turn_ctx(handles)
}

fn linear_runtime(asking_for_credentials: bool) -> McpRuntime {
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.discovery = DiscoveryState::Complete;
    let mut linear = McpServer::configured(ServerConfig {
        name: "linear".to_owned(),
        transport: trogonai_harness_mcp::contract::McpTransport::Stdio,
        command: Some("server".to_owned()),
        enabled: true,
        ..ServerConfig::default()
    });
    linear.state = ServerState::Failed;
    if asking_for_credentials {
        linear.pending_auth_challenge = Some(Default::default());
    }
    runtime.servers = vec![linear];
    runtime
}

fn context_for(session: crate::active_session::ActiveSessionState) -> AcpContext<OfflineTransport> {
    let mut state = server_state_writing(crate::fixture::Collected::default());
    state.active_session = Some(session);
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(
        handles,
        crate::prompt::context::CapturedTurnPolicy::captured_from(&crate::prompt_seam::PromptRequest {
            input: Default::default(),
            id: None,
            params: None,
            mode: trogonai_harness_types::ModeId::new("inspect").expect("valid mode id"),
            permission_mode: trogonai_harness_contracts::permission::PermissionMode::Ask,
        }),
    )
}

fn fixed_context(context: &AcpContext<OfflineTransport>) -> Vec<String> {
    let mut messages = Vec::new();
    futures_executor::block_on(SurfaceContext::append_fixed(context, &mut messages));
    messages
        .iter()
        .filter_map(|message| message.content().map(str::to_owned))
        .collect()
}

#[test]
fn a_later_turn_is_told_once_that_a_server_changed_availability() {
    let change = "MCP server availability changed since earlier in this session";
    let session = active_session();

    futures_executor::block_on(
        session
            .mcp
            .install(Some(crate::session_mcp::LiveMcp::unwatched(linear_runtime(true)))),
    );
    let first = fixed_context(&context_for(session.clone()));
    assert!(first.iter().any(|text| text.contains("<mcp_servers>")));
    assert!(
        !first.iter().any(|text| text.contains(change)),
        "the first catalog of a session is quiet: {first:?}"
    );

    futures_executor::block_on(
        session
            .mcp
            .install(Some(crate::session_mcp::LiveMcp::unwatched(linear_runtime(false)))),
    );
    let second = fixed_context(&context_for(session.clone()));
    let notice = second
        .iter()
        .find(|text| text.contains(change))
        .unwrap_or_else(|| panic!("the change is reported to the next turn: {second:?}"));
    assert!(notice.contains("linear: authentication_required -> failed"), "{notice}");

    let third = fixed_context(&context_for(session.clone()));
    assert!(!third.iter().any(|text| text.contains(change)), "{third:?}");
}

#[test]
fn a_connection_with_a_subagent_store_can_acknowledge_parent_turn_context() {
    let handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store();
    let context = turn_ctx(handles);

    assert!(context.handles().connection.borrow().subagent_store.is_some());
    futures_executor::block_on(ParentTurnContext::acknowledge(&context, &[]));
}
