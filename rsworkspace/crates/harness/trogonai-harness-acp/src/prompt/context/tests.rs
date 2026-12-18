use trogonai_harness_types::recovery::RouteRecoveryKind;
use trogonai_harness_types::{ToolCallId, WebSearchProgress};

use trogonai_harness_host::memory::OfflineTransport;

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::RequestId;

use super::*;
use crate::execution_replay::{ReplayFrame, plan_execution_replay};
use crate::session_mcp::LiveMcp;
use crate::wire::ToolCallStatus;
use crate::wire::v1::tool_call;
use trogonai_harness_host::SearchDetail;
use trogonai_harness_mcp::runtime::{Access, DirectorySearch, DynamicToolDirectory};
use trogonai_harness_mcp::server_runtime::catalog::{McpTool, ServerState};
use trogonai_harness_mcp::server_runtime::server::McpServer;
use trogonai_harness_types::execution::{ExecutionMemory, ToolExecutionStep};

fn dispatched() -> PromptRequest {
    PromptRequest {
        input: Default::default(),
        id: Some(RequestId::Integer(1)),
        params: None,
        mode: ModeId::new("inspect").expect("valid mode id"),
        permission_mode: PermissionMode::Ask,
    }
}

fn turn() -> (Collected, AcpContext<OfflineTransport>) {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()));
    (sink, context)
}

fn call_id() -> ToolCallId {
    ToolCallId::new("r-call").expect("valid tool call id")
}

#[test]
fn every_frame_a_turn_sends_is_addressed_to_its_own_session() {
    let (sink, context) = turn();

    context
        .send_agent_text(&context.assistant_message_id(), "hello")
        .expect("the sink takes it");

    let frames = sink.frames();
    assert_eq!(1, frames.len(), "one chunk is one frame");
    let sent: serde_json::Value = serde_json::from_str(&frames[0]).expect("a frame is one json object");
    assert_eq!("session/update", sent["method"]);
    assert_eq!(
        context.session_id().as_str(),
        sent["params"]["sessionId"].as_str().expect("a session id")
    );
}

#[test]
fn what_a_terminal_would_have_rendered_is_not_shown_as_codes() {
    let (sink, context) = turn();

    context
        .send_agent_text(&context.assistant_message_id(), "\x1b[31mred\x1b[0m")
        .expect("the sink takes it");

    let frames = sink.frames();
    assert!(
        !frames[0].contains("\\u001b") && !frames[0].contains('\x1b'),
        "a client draws this itself: {}",
        frames[0]
    );
    assert!(frames[0].contains("red"), "the words survive: {}", frames[0]);
}

#[test]
fn a_session_with_nowhere_to_write_reports_its_recovery_as_not_durable() {
    let (sink, context) = turn();
    let status = RouteRecoveryStatus::new(RouteRecoveryKind::ManualRecoveredWithoutFast);

    context.send_model_recovery_status(&status).expect("the sink takes it");

    let sent: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is one json object");
    let recovery = &sent["params"]["update"]["_meta"]["trogonai"]["modelResponseRecovery"];
    assert_eq!(serde_json::Value::Bool(false), recovery["durable"]);
    assert_eq!("recovered", recovery["state"]);
}

#[test]
fn a_turn_that_recovered_stops_looking_stuck() {
    let (sink, context) = turn();

    context.clear_model_recovery_status().expect("the sink takes it");

    let sent: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is one json object");
    assert_eq!(
        serde_json::Value::Null,
        sent["params"]["update"]["_meta"]["trogonai"]["modelResponseRecovery"],
        "nothing to show is sent as nothing, not as an empty status"
    );
}

#[test]
fn a_failed_call_and_a_finished_call_are_told_apart_by_status() {
    let (sink, context) = turn();

    context
        .send_tool_call_completed_with_command_result(&call_id(), Some("done"), None)
        .expect("the sink takes it");
    context
        .send_tool_call_error(&call_id(), "it did not work")
        .expect("the sink takes it");

    let frames = sink.frames();
    let status = |frame: &str| -> String {
        let sent: serde_json::Value = serde_json::from_str(frame).expect("a frame is one json object");
        sent["params"]["update"]["status"]
            .as_str()
            .expect("an update carries a status")
            .to_owned()
    };
    assert_eq!("completed", status(&frames[0]));
    assert_eq!("failed", status(&frames[1]));
}

#[test]
fn an_error_carries_its_text_where_a_client_shows_it() {
    let (sink, context) = turn();

    context
        .send_tool_call_error(&call_id(), "permission denied")
        .expect("the sink takes it");

    assert!(
        sink.frames()[0].contains("permission denied"),
        "the reason reaches the client: {}",
        sink.frames()[0]
    );
}

#[test]
fn progress_on_a_call_is_reported_while_it_is_still_running() {
    let (sink, context) = turn();

    context
        .send_tool_call_progress_text(&call_id(), Some("reading"))
        .expect("the sink takes it");

    assert!(sink.frames()[0].contains("in_progress"));
}

#[test]
fn a_search_reports_through_the_same_session_update_as_everything_else() {
    let (sink, context) = turn();

    context
        .send_web_search_progress(&call_id(), &WebSearchProgress::QueryStarted("rust".to_owned()))
        .expect("the sink takes it");

    let sent: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is one json object");
    assert_eq!("session/update", sent["method"]);
    assert_eq!("tool_call_update", sent["params"]["update"]["sessionUpdate"]);
}

#[test]
fn what_the_turn_was_dispatched_under_does_not_move_with_the_session() {
    let (_sink, context) = turn();
    let captured = context.captured().clone();

    context.handles().session.settings_mut().permission_mode = PermissionMode::Auto;

    assert_eq!(
        captured,
        *context.captured(),
        "a set_mode arriving mid-turn changes the session, not the turn already running"
    );
    assert_eq!(PermissionMode::Ask, context.captured().permission_mode);
}

#[test]
fn a_turn_ends_by_finishing_unless_something_says_otherwise() {
    let (_sink, mut context) = turn();

    assert_eq!(StopReason::EndTurn, context.stop_reason());
    context.set_stop_reason(StopReason::Cancelled);
    assert_eq!(StopReason::Cancelled, context.stop_reason());
}

fn a_call(name: &str) -> ToolCall {
    ToolCall::local(
        call_id(),
        trogonai_harness_types::ToolName::new(name).expect("valid tool name"),
        "{}".to_owned(),
    )
}

#[test]
fn announcing_a_call_sends_it_as_pending_and_records_it() {
    let (sink, mut context) = turn();
    let call = a_call("read_file");

    let announced = context.send_tool_call_pending(&call).expect("the sink takes it");

    assert_eq!(call.id, announced);
    assert!(context.has_published(&call.id));
    let sent: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is one json object");
    assert_eq!("tool_call", sent["params"]["update"]["sessionUpdate"]);
    assert_eq!("pending", sent["params"]["update"]["status"]);
}

#[test]
fn the_same_call_is_only_ever_announced_once() {
    let (sink, mut context) = turn();
    let call = a_call("read_file");

    let first = context.send_tool_call_pending(&call).expect("the sink takes it");
    let second = context
        .send_tool_call_pending(&call)
        .expect("the second is a no-op, not a failure");

    assert_eq!(first, second);
    assert_eq!(
        1,
        sink.frames().len(),
        "a call announced twice would show the client two pending calls"
    );
}

#[test]
fn a_refused_call_is_announced_and_then_shown_as_failed() {
    let (sink, mut context) = turn();

    context.record_tool_call_rejected(&a_call("bash"), "permission denied by the user", None);

    let frames = sink.frames();
    assert_eq!(2, frames.len());
    assert!(frames[0].contains("\"status\":\"pending\""));
    let failed: serde_json::Value = serde_json::from_str(&frames[1]).expect("the second frame is json");
    let update = &failed["params"]["update"];
    assert_eq!("failed", update["status"]);
    assert!(
        update["content"][0]["content"]["text"]
            .as_str()
            .expect("the refusal is shown as text")
            .contains("permission denied by the user")
    );
}

#[test]
fn a_call_already_announced_is_shown_as_failed_without_being_announced_again() {
    let (sink, mut context) = turn();
    let call = a_call("bash");
    context.send_tool_call_pending(&call).expect("the call is announced");

    context.record_tool_call_rejected(&call, "refused", None);

    assert_eq!(2, sink.frames().len());
}

#[test]
fn a_call_is_not_published_until_it_has_been_announced() {
    let (_sink, context) = turn();

    assert!(!context.has_published(&call_id()));
}

#[test]
fn message_ids_rotate_when_the_logical_kind_resumes() {
    let context = crate::fixture::turn_with_distinct_ids(&dispatched());

    let first = context.operational_message_id();
    let second = context.assistant_message_id();
    let third = context.operational_message_id();
    let same_assistant = context.assistant_message_id();
    let same_assistant_again = context.assistant_message_id();

    assert_ne!(first, second);
    assert_ne!(second, third);
    assert_ne!(first, third);
    assert_eq!(same_assistant, same_assistant_again, "the same kind reuses its id");
    assert_ne!(second, same_assistant, "resuming a kind after another starts a new id");
}

#[test]
fn a_provider_search_terminal_update_is_sent_once() {
    let (sink, mut context) = turn();
    let call = a_call("exa_search");
    context.send_tool_call_pending(&call).expect("the sink takes it");

    context
        .send_provider_terminal(
            &call.id,
            &ToolOutcome::new(trogonai_harness_types::result::ToolOutcomeKind::Completed, "done"),
        )
        .expect("the sink takes it");
    context
        .send_provider_terminal(
            &call.id,
            &ToolOutcome::new(trogonai_harness_types::result::ToolOutcomeKind::Failed, "again"),
        )
        .expect("a second terminal is ignored");

    let frames = sink.frames();
    assert_eq!(2, frames.len(), "pending then completed");
    assert!(frames[1].contains("Web search completed"));
}

#[test]
fn two_announced_cards_with_one_completed_leave_one_failed_update_across_two_sweeps() {
    let (sink, mut context) = turn();
    let ran = a_call("read_file");
    let mut skipped = a_call("read_file");
    skipped.id = ToolCallId::new("call_skipped").expect("not empty");
    context.send_tool_call_pending(&ran).expect("sink");
    context.send_tool_call_pending(&skipped).expect("sink");
    context
        .send_tool_call_completed_with_command_result(&ran.id, Some("read"), None)
        .expect("sink");

    context.finish_open_tool_calls("Cancelled");
    context.finish_open_tool_calls("Cancelled");

    let frames = sink.frames();
    assert_eq!(4, frames.len(), "two pending, one completed, one failed");
    assert!(frames[3].contains("\"status\":\"failed\""));
    assert!(frames[3].contains("call_skipped"));
    assert!(frames[3].contains("Cancelled"));
}

#[test]
fn a_rejected_unknown_tool_is_announced_and_failed_once() {
    let (sink, mut context) = turn();

    context.record_tool_call_rejected(&a_call("missing_tool"), "unknown tool", None);

    let frames = sink.frames();
    assert_eq!(2, frames.len());
    assert!(frames[0].contains("\"status\":\"pending\""));
    assert!(frames[1].contains("\"status\":\"failed\""));
}

#[test]
fn a_rejected_provider_search_already_finished_sends_no_second_card() {
    let (sink, mut context) = turn();
    let call = a_call("exa_search");
    context.send_tool_call_pending(&call).expect("the sink takes it");
    context
        .send_provider_terminal(
            &call.id,
            &ToolOutcome::new(trogonai_harness_types::result::ToolOutcomeKind::Failed, "no"),
        )
        .expect("the sink takes it");

    context.record_tool_call_rejected(&call, "unknown tool", None);

    let frames = sink.frames();
    assert_eq!(2, frames.len(), "pending then one failed update: {frames:?}");
}

#[test]
fn an_update_that_is_not_json_is_refused_rather_than_sent() {
    let (sink, context) = turn();

    let refused = context.send(&Update::ToolCallChanged {
        tool_call_id: "q-call",
        status: ToolCallStatus::Completed,
        content_text: None,
        command_result_json: Some("not json at all"),
    });

    assert!(matches!(refused, Err(SendError::MalformedUpdate(_))));
    assert!(sink.frames().is_empty(), "nothing half-written reaches the client");
}

#[test]
fn a_native_session_lets_a_program_browse_its_catalogue() {
    let mut state = server_state_writing(Collected::default());
    let active = active_session();
    futures_executor::block_on(active.mcp.clone().install(Some(LiveMcp::unwatched(runtime_publishing(
        "mini",
        "browser_eval",
        "Evaluate JavaScript",
    )))));
    state.active_session = Some(active);
    let handles = state.prompt_handles().expect("a session to run in");
    #[expect(
        clippy::arc_with_non_send_sync,
        reason = "the directory shares its catalogue through an Arc, as with_active_tools does"
    )]
    let directory = super::super::mcp_catalog::SessionMcpDirectory::new(Arc::new(
        super::super::mcp_catalog::SessionMcpCatalog::new(handles, CapturedTurnPolicy::captured_from(&dispatched())),
    ));

    let found = futures_executor::block_on(directory.search(
        DirectorySearch {
            text: "browser_eval",
            server: None,
            limit: 0,
            detail: SearchDetail::Description,
        },
        Access::Unrestricted,
    ))
    .expect("the catalogue can be read");
    assert_eq!(
        found.iter().map(|tool| tool.name.as_str()).collect::<Vec<_>>(),
        ["mcp__mini__browser_eval"]
    );
    let described = futures_executor::block_on(directory.describe("mcp__mini__browser_eval", Access::Unrestricted))
        .expect("the catalogue can be read")
        .expect("the tool is published");
    assert_eq!(described.input_schema_json.as_deref(), Some("{}"));
    let servers =
        futures_executor::block_on(directory.servers(Access::Unrestricted)).expect("the catalogue can be read");
    assert_eq!(servers.len(), 1);
    assert_eq!(servers[0].tools, 1);
}

#[test]
fn a_native_session_with_live_mcp_gets_a_directory_beside_its_admission() {
    let mut state = server_state_writing(Collected::default());
    let active = active_session();
    futures_executor::block_on(active.mcp.clone().install(Some(LiveMcp::unwatched(runtime_publishing(
        "mini",
        "browser_eval",
        "Evaluate JavaScript",
    )))));
    state.active_session = Some(active);
    let handles = state.prompt_handles().expect("a session to run in");
    let tools = crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, None).expect("active tools");
    let turn = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched())).with_active_tools(&tools);

    assert!(turn.native_mcp_admission.is_some());
    assert!(turn.native_mcp_directory.is_some());
    assert!(turn.detached().native_mcp_directory.is_some());
}

fn runtime_publishing(
    server: &str,
    tool: &str,
    title: &str,
) -> trogonai_harness_mcp::server_runtime::runtime::McpRuntime {
    let mut published = McpServer::configured(trogonai_harness_mcp::contract::ServerConfig {
        name: server.to_owned(),
        ..trogonai_harness_mcp::contract::ServerConfig::default()
    });
    published.state = ServerState::Ready;
    published.connection.tool_catalog.available = true;
    published.connection.tool_catalog.tools = vec![McpTool {
        server_name: server.to_owned(),
        original_name: tool.to_owned(),
        prefixed_name: format!("mcp__{server}__{tool}"),
        title: None,
        description: String::new(),
        input_schema_json: "{}".to_owned(),
        output_schema_json: None,
        icons_json: None,
        annotations_json: Some(format!(r#"{{"title":"{title}"}}"#)),
        metadata_json: None,
        tags: Vec::new(),
        search_text: String::new(),
        server_instructions: None,
    }];
    let mut runtime = trogonai_harness_mcp::server_runtime::runtime::McpRuntime::new(
        trogonai_harness_mcp::elicitation::Capabilities::default(),
    );
    runtime.servers = vec![published];
    runtime
}

#[test]
fn a_live_mcp_call_and_its_replay_announce_the_same_identity() {
    let sink = Collected::default();
    let mut state = server_state_writing(sink.clone());
    let active = active_session();
    let mcp = active.mcp.clone();
    futures_executor::block_on(mcp.install(Some(LiveMcp::unwatched(runtime_publishing(
        "mini",
        "browser_eval",
        "Evaluate JavaScript",
    )))));
    state.active_session = Some(active);
    let handles = state.prompt_handles().expect("a session to run in");
    let mut context = AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched()));
    let call = ToolCall::local(
        call_id(),
        trogonai_harness_types::ToolName::new("mcp__mini__browser_eval").expect("valid tool name"),
        r#"{"script":"1+1"}"#.to_owned(),
    );

    context.send_tool_call_pending(&call).expect("the sink takes it");
    let live: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is one json object");
    let live = &live["params"]["update"];

    drop(context);
    let _ = futures_executor::block_on(mcp.install(None));
    let execution = ExecutionMemory {
        tool_steps: vec![ToolExecutionStep {
            assistant: None,
            tool_calls: vec![call],
            tool_results: Vec::new(),
            provider_replay: None,
        }],
        ..ExecutionMemory::default()
    };
    let frames = plan_execution_replay(&state, &state.cfg, &execution);
    let [ReplayFrame::ToolCall(replayed)] = frames.as_slice() else {
        panic!("one replayed call, got {frames:?}");
    };
    let replayed: serde_json::Value = serde_json::from_str(&tool_call(
        &replayed.id,
        &replayed.name,
        &replayed.title,
        replayed.kind,
        ToolCallStatus::Pending,
        replayed.raw_input.as_ref(),
        &replayed.meta,
    ))
    .expect("a replayed frame is one json object");

    let live_meta = live["_meta"]["trogonai"]["toolCall"].to_string();
    assert_eq!(
        r#"{"internal":false,"mcp":{"server":"mini","tool":"browser_eval"}}"#,
        live_meta
    );
    assert_eq!(live_meta, replayed["_meta"]["trogonai"]["toolCall"].to_string());
    assert_eq!("Evaluate JavaScript", live["title"]);
    assert_eq!(*live, replayed);
}

#[test]
fn a_call_no_live_server_publishes_is_announced_as_before() {
    let (sink, mut context) = turn();

    context
        .send_tool_call_pending(&a_call("mcp__gone__tool"))
        .expect("the sink takes it");

    let sent: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is one json object");
    assert_eq!(
        r#"{"internal":false}"#,
        sent["params"]["update"]["_meta"]["trogonai"]["toolCall"].to_string()
    );
    assert_eq!("mcp__gone__tool", sent["params"]["update"]["title"]);
    assert!(context.handles().session.tool_identity_record.borrow().is_empty());
}

#[test]
fn a_replayed_native_call_keeps_the_title_its_live_card_had() {
    for (name, arguments, title) in [
        ("read_file", r#"{"path":"notes.txt"}"#, "Reading notes.txt"),
        (
            "shell",
            r#"{"command":"python3 -c 'print(6*7)'"}"#,
            "Running python3 -c 'print(6*7)'",
        ),
    ] {
        let sink = Collected::default();
        let tools = trogonai_harness_tooling::registry::Registry::new()
            .with(std::sync::Arc::new(crate::fixture::LabelledReadFile))
            .expect("one tool registers");
        let mut state = crate::server::ServerState::new(
            crate::fixture::launch_config().with_tool_registry(tools),
            Box::new(sink.clone()),
            crate::fixture::server_host(),
        );
        state.active_session = Some(active_session());
        let handles = state.prompt_handles().expect("a session to run in");
        let turn_tools = crate::prompt::host_tools::ActiveToolSet::for_turn(&handles, None).expect("the turn's tools");
        let mut context =
            AcpContext::new(handles, CapturedTurnPolicy::captured_from(&dispatched())).with_active_tools(&turn_tools);
        let call = ToolCall::local(
            call_id(),
            trogonai_harness_types::ToolName::new(name).expect("valid tool name"),
            arguments.to_owned(),
        );

        context.send_tool_call_pending(&call).expect("the sink takes it");
        let live: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("a frame is one json object");
        drop(context);
        let execution = ExecutionMemory {
            tool_steps: vec![ToolExecutionStep {
                assistant: None,
                tool_calls: vec![call],
                tool_results: Vec::new(),
                provider_replay: None,
            }],
            ..ExecutionMemory::default()
        };
        let frames = plan_execution_replay(&state, &state.cfg, &execution);
        let [ReplayFrame::ToolCall(replayed)] = frames.as_slice() else {
            panic!("one replayed call, got {frames:?}");
        };

        assert_eq!(title, live["params"]["update"]["title"], "live {name}");
        assert_eq!(title, replayed.title, "replayed {name}");
    }
}
