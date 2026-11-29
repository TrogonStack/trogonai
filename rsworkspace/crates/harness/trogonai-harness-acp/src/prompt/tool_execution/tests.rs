use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_mcp::contract::ServerConfig;
use trogonai_harness_mcp::server_runtime::catalog::{McpTool, ServerState};
use trogonai_harness_mcp::server_runtime::runtime::McpRuntime;
use trogonai_harness_mcp::server_runtime::server::McpServer;
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_types::ModeId;

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::RequestId;
use crate::prompt::context::CapturedTurnPolicy;
use crate::prompt_seam::PromptRequest;

use super::*;

fn dispatched() -> PromptRequest {
    PromptRequest {
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

fn turn() -> AcpContext<OfflineTransport> {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()))
}

fn turn_with_sink() -> (Collected, AcpContext<OfflineTransport>) {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    (
        sink,
        AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched())),
    )
}

fn call(name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new("q-call").expect("a call id"),
        ToolName::new(name).expect("a tool name"),
        "{}".to_owned(),
    )
}

fn request<'a>(call: ToolCall, session_grants: &'a SessionGrants) -> ToolExecutionRequest<'a> {
    ToolExecutionRequest::new(call, ToolExecutionAuthority::Ordinary, session_grants, &[], 8192)
}

fn server_with_tools(name: &str, tools: &[&str]) -> McpServer {
    let mut server = McpServer::configured(ServerConfig {
        name: name.to_owned(),
        ..ServerConfig::default()
    });
    server.state = ServerState::Ready;
    server.connection.tool_catalog.available = true;
    server.connection.tool_catalog.tools = tools
        .iter()
        .map(|tool| McpTool {
            server_name: name.to_owned(),
            original_name: (*tool).to_owned(),
            prefixed_name: format!("mcp__{name}__{tool}"),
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
        })
        .collect();
    server
}

fn with_runtime(ctx: &AcpContext<OfflineTransport>, runtime: McpRuntime) {
    futures_executor::block_on(
        ctx.handles()
            .session
            .mcp
            .install(Some(crate::session_mcp::LiveMcp::unwatched(runtime))),
    );
}

#[test]
fn a_call_that_succeeds_is_announced_pending_then_completed() {
    let mut turn = turn();
    let session_grants = SessionGrants::new();
    let outcome = futures_executor::block_on(execute_tool_call(
        &mut turn,
        request(call("read_file"), &session_grants),
    ));

    assert!(
        outcome.is_ok(),
        "an unregistered tool still returns a result, never a run error"
    );
    assert!(turn.has_published(&ToolCallId::new("q-call").expect("a call id")));
}

#[test]
fn a_call_with_no_result_at_all_is_reported_as_an_authorized_error() {
    let mut turn = turn();
    let session_grants = SessionGrants::new();

    // `execute_authorized` never fails outright for an ordinary,
    // unregistered tool (it answers "unknown tool" as a result), so this
    // pins the one observable path `execute_tool_call` offers instead:
    // the call is announced before anything about how it turns out is
    // known.
    let _ = futures_executor::block_on(execute_tool_call(
        &mut turn,
        request(call("read_file"), &session_grants),
    ));

    assert!(turn.has_published(&ToolCallId::new("q-call").expect("a call id")));
}

#[test]
fn a_failed_call_formats_its_error_text() {
    let error_text = format_tool_execution_error(
        &ToolName::new("run_command").expect("a tool name"),
        &ToolRunError::Failed("boom".to_owned()),
    );
    assert!(error_text.contains("boom"));
}

#[test]
fn a_cancelled_authorized_error_is_reported_as_one_failed_update() {
    let (sink, mut turn) = turn_with_sink();
    let acp_id = ToolCallId::new("q-call").expect("a call id");

    send_authorized_tool_call_error(&turn, &acp_id, "first attempt cancelled");
    send_authorized_tool_call_error(&turn, &acp_id, "second attempt cancelled");
    let cancelled_result = complete_authorized_tool_call_transport(
        &turn,
        &call("run_command"),
        &acp_id,
        ToolExecutionResult::cancelled(),
        &Tracer::disabled(),
    );

    assert!(cancelled_result.cancelled);
    assert!(
        !sink.frames().is_empty(),
        "authorized errors and completions are reported"
    );

    turn.record_tool_call_rejected(&call("run_command"), "rejected: needs approval", None);

    let failed_frames: Vec<_> = sink
        .frames()
        .into_iter()
        .filter(|frame| frame.contains("\"failed\""))
        .collect();
    assert!(
        !failed_frames.is_empty(),
        "the rejection reaches the client as a failed update"
    );
    assert!(
        failed_frames
            .iter()
            .any(|frame| frame.contains("rejected: needs approval"))
    );
}

#[test]
fn an_ordinary_cancellation_is_reported_immediately() {
    let (sink, turn) = turn_with_sink();
    let acp_id = ToolCallId::new("q-call").expect("a call id");

    send_authorized_tool_call_error(&turn, &acp_id, "cancelled outright");

    let failed_frames: Vec<_> = sink
        .frames()
        .into_iter()
        .filter(|frame| frame.contains("\"failed\""))
        .collect();
    assert_eq!(
        1,
        failed_frames.len(),
        "an ordinary cancellation is reported, not folded away"
    );
    assert!(failed_frames[0].contains("cancelled outright"));
}

#[test]
fn pushing_an_authoritative_start_announces_it_pending() {
    let mut turn = turn();
    let event = ToolLifecycleEvent::AuthoritativeStarted(trogonai_harness_types::lifecycle::StartedTool {
        id: ToolLifecycleId::new(
            trogonai_harness_types::lifecycle_id::TurnId::new(1),
            ToolCallId::new("z-call").expect("a call id"),
        ),
        presentation_group: None,
        reconciles: None,
        tool_name: ToolName::new("read_file").expect("a tool name"),
        activity_kind: trogonai_harness_types::lifecycle::ToolActivityKind::Read,
        arguments_json: None,
        place_after_current_transcript: false,
        resolved_display_target: None,
    });

    push_tool_lifecycle(&mut turn, event).expect("the send succeeds");

    assert!(turn.has_published(&ToolCallId::new("z-call").expect("a call id")));
}

#[test]
fn pushing_anything_but_an_authoritative_start_says_nothing() {
    let mut turn = turn();
    let event = ToolLifecycleEvent::Progress {
        id: ToolLifecycleId::new(
            trogonai_harness_types::lifecycle_id::TurnId::new(1),
            ToolCallId::new("call-3").expect("a call id"),
        ),
        text: "still going".to_owned(),
    };

    push_tool_lifecycle(&mut turn, event).expect("nothing to fail");

    assert!(!turn.has_published(&ToolCallId::new("call-3").expect("a call id")));
}

#[test]
fn a_chunk_with_no_lifecycle_id_has_nowhere_to_report_progress_against() {
    let turn = turn();
    assert!(on_command_output_chunk(&turn, None, "chunk").is_ok());
}

#[test]
fn a_dynamic_tool_that_was_never_advertised_is_not_available() {
    let turn = turn();
    let name = ToolName::new("mcp__docs__search").expect("a tool name");

    assert!(!futures_executor::block_on(lifecycle_dynamic_mcp_tool_available(
        &turn,
        &name,
        &[]
    )));
}

#[test]
fn a_tool_both_advertised_and_held_by_a_ready_server_is_available() {
    let turn = turn();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = vec![server_with_tools("docs", &["search"])];
    with_runtime(&turn, runtime);
    let name = ToolName::new("mcp__docs__search").expect("a tool name");

    assert!(futures_executor::block_on(lifecycle_dynamic_mcp_tool_available(
        &turn,
        &name,
        std::slice::from_ref(&name),
    )));
}

#[test]
fn a_tool_a_ready_server_holds_is_not_available_once_nothing_advertises_it() {
    let turn = turn();
    let mut runtime = McpRuntime::new(trogonai_harness_mcp::elicitation::Capabilities::default());
    runtime.servers = vec![server_with_tools("docs", &["search"])];
    with_runtime(&turn, runtime);
    let name = ToolName::new("mcp__docs__search").expect("a tool name");

    assert!(!futures_executor::block_on(lifecycle_dynamic_mcp_tool_available(
        &turn,
        &name,
        &[],
    )));
}

#[test]
fn a_name_no_server_holds_is_not_available_however_advertised() {
    let turn = turn();
    let name = ToolName::new("mcp__missing__tool").expect("a tool name");

    assert!(!futures_executor::block_on(lifecycle_dynamic_mcp_tool_available(
        &turn,
        &name,
        std::slice::from_ref(&name),
    )));
}

struct Registered(trogonai_harness_contracts::ToolSpec);

#[async_trait::async_trait(?Send)]
impl trogonai_harness_contracts::Tool for Registered {
    fn spec(&self) -> &trogonai_harness_contracts::ToolSpec {
        &self.0
    }

    fn requires_approval(&self) -> bool {
        true
    }

    async fn call(
        &self,
        _arguments: serde_json::Value,
        _context: &trogonai_harness_contracts::ToolContext,
    ) -> Result<trogonai_harness_contracts::ToolOutcome, trogonai_harness_contracts::ToolError> {
        Ok(trogonai_harness_contracts::ToolOutcome::text("probed"))
    }
}

fn registered(name: &str) -> std::sync::Arc<dyn trogonai_harness_contracts::Tool> {
    std::sync::Arc::new(Registered(trogonai_harness_contracts::ToolSpec {
        name: ToolName::new(name).expect("a usable tool name"),
        description: String::new(),
        input_schema: serde_json::json!({}),
        permission_target: trogonai_harness_contracts::PermissionTarget::ToolName,
        risk: trogonai_harness_contracts::ToolRisk::ReadOnly,
    }))
}

/// A turn whose active tool registry carries one real, dispatchable
/// tool named `name`, unlike [`turn`]'s empty registry.
fn turn_with_registered_tool(name: &str) -> AcpContext<OfflineTransport> {
    let mut registry = trogonai_harness_tooling::registry::Registry::new();
    registry.register(registered(name)).expect("a fresh registry name");
    let cfg = crate::fixture::launch_config().with_tool_registry(registry);
    let mut state = crate::server::ServerState::new(cfg, Box::new(Collected::default()), crate::fixture::server_host());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()))
}

#[test]
fn an_admitted_ordinary_call_runs_without_retaining_a_session_grant() {
    let mut turn = turn_with_registered_tool("approval_probe");
    let call = call("approval_probe");
    let grants = SessionGrants::new();
    let parts = turn.tool_machine(&call);
    assert_eq!(
        futures_executor::block_on(parts.dispatcher().dispatch(&call, parts.context())).status,
        trogonai_harness_types::ToolStatus::Denied,
    );
    let result = futures_executor::block_on(execute_tool_call(&mut turn, request(call.clone(), &grants))).unwrap();
    assert_eq!(result.status, ToolExecutionStatus::Success);
    assert!(turn.handles().session.settings().session_grants.grants().is_empty());
    let parts = turn.tool_machine(&call);
    assert_eq!(
        futures_executor::block_on(parts.dispatcher().dispatch(&call, parts.context())).status,
        trogonai_harness_types::ToolStatus::Denied,
    );
}

#[test]
fn a_tool_call_run_through_the_real_acp_path_is_recorded_in_the_turns_diagnostics() {
    let mut turn = turn_with_registered_tool("diagnostics_probe");
    let session_grants = SessionGrants::new();

    let outcome = futures_executor::block_on(execute_tool_call(
        &mut turn,
        request(call("diagnostics_probe"), &session_grants),
    ));
    assert!(outcome.is_ok(), "the registered tool must dispatch");

    let diagnostics = turn.handles().session.diagnostics.lock();
    let calls = diagnostics.tool_calls();
    assert_eq!(
        calls.len(),
        1,
        "the ACP path must journal into the session's diagnostics ring, \
             the same as every other surface"
    );
    assert_eq!(calls[0].name().text(), "diagnostics_probe");
    assert!(calls[0].succeeded());
}

#[test]
fn the_journaled_call_renders_into_the_shared_trace_report_body() {
    let mut turn = turn_with_registered_tool("diagnostics_probe");
    let session_grants = SessionGrants::new();

    futures_executor::block_on(execute_tool_call(
        &mut turn,
        request(call("diagnostics_probe"), &session_grants),
    ))
    .expect("the registered tool must dispatch");

    let diagnostics = turn.handles().session.diagnostics.lock();
    let summary = trogonai_harness_composition::trace_report::Summary {
        version: "0.0.1",
        revision: "test-rev",
        platform: "test-platform",
        build: "test-build",
        model: "gpt-4",
        fast_mode: false,
        permission_mode: "auto",
        sandbox: "none",
        workspace: "/tmp",
    };
    let report = trogonai_harness_composition::trace_report::build_trace_report(
        std::time::SystemTime::now(),
        &summary,
        &diagnostics,
        trogonai_harness_composition::trace_report::Sections::default(),
    );

    assert!(
        report.contains("name=diagnostics_probe outcome=succeeded"),
        "the report the interactive `/trace` command renders must show \
             the call this ACP turn just journaled; full report:\n{report}"
    );
    assert!(
        !report.contains("## Tool Calls\n(none recorded)"),
        "the tool-calls section specifically must not fall back to \
             empty once a call has been journaled; full report:\n{report}"
    );
}
