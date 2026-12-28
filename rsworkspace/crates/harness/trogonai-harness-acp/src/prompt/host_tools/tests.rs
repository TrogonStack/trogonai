use std::num::NonZeroU64;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::TurnId;

use crate::fixture::{Collected, active_session, server_state_writing};
use crate::jsonrpc::Message;
use crate::prompt_seam::PromptHandles;
use crate::wire::ProtocolVersion;

use std::path::{Path, PathBuf};

use trogonai_harness_agent::workspace_tools::{WorkspaceTools, WorkspaceToolsUnavailableError};
use trogonai_harness_workspace::root::WorkspaceRoot;

use super::*;

fn handles_with_manifest(sink: Collected, manifest: serde_json::Value) -> PromptHandles<OfflineTransport> {
    let mut state = server_state_writing(sink);
    state.active_session = Some(active_session());
    state.connection.borrow_mut().host_tools_manifest = Some(manifest);
    state.prompt_handles().expect("a session to run in")
}

fn invocation(handles: &PromptHandles<OfflineTransport>) -> HostToolInvocation {
    HostToolInvocation {
        session_id: handles.session.session_id.clone(),
        turn_id: TurnId::new(1),
        call_id: ToolCallId::new("q-call").expect("call id"),
        name: ToolName::new("lookup").expect("tool name"),
        arguments_json: "{}".to_owned(),
        workspace_ids: Vec::new(),
        input_bytes: NonZeroU64::new(2).expect("nonzero input"),
        max_result_bytes: NonZeroU64::new(4096).expect("nonzero limit"),
        deadline: None,
        cancel: handles.session.cancel_token.clone(),
        replay_policy: trogonai_harness_contracts::HostToolReplayPolicy::Never,
        approved_read: None,
        home: None,
        read_judge: None,
    }
}

#[test]
fn host_tools_replace_the_native_registry_when_a_manifest_is_present() {
    let manifest = json!([{
        "name": "lookup",
        "description": "Lookup",
        "inputSchema": {"type": "object"}
    }]);
    let handles = handles_with_manifest(Collected::default(), manifest);
    let active = ActiveToolSet::for_turn(&handles, None).expect("valid manifest");
    assert!(
        active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "lookup")
    );
}

#[test]
fn a_host_tool_call_reaches_the_client_and_reads_its_answer() {
    for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
        let sink = Collected::default();
        let manifest = json!([{
            "name": "lookup",
            "description": "Lookup",
            "inputSchema": {"type": "object"}
        }]);
        let handles = handles_with_manifest(sink.clone(), manifest);
        handles.connection.borrow_mut().protocol_version = version;
        let outbound = Arc::clone(&handles.outbound);

        let mut waiting = Box::pin(call_host_tool(&handles, invocation(&handles)));
        let waker = futures_util::task::noop_waker();
        let mut cx = std::task::Context::from_waker(&waker);
        assert!(
            waiting.as_mut().poll(&mut cx).is_pending(),
            "the call waits for the client"
        );

        let parsed: serde_json::Value = sink
            .frames()
            .iter()
            .map(|frame| serde_json::from_str(frame).expect("json frame"))
            .find(|frame: &serde_json::Value| frame.get("id").is_some())
            .expect("the host tool request was sent");
        assert_eq!(parsed["method"], crate::wire::TOOL_CALL_METHOD, "{version:?}");
        let id = parsed["id"].as_i64().expect("numeric id");
        assert_eq!(parsed["params"]["toolCallId"], "q-call");
        assert!(outbound.deliver_client_response(&Message {
            id: Some(RequestId::Integer(id)),
            method: String::new(),
            params: None,
            result: Some(json!({"toolCallId": "q-call", "content": "done"})),
            error: None,
        }));

        let outcome = block_on(waiting);
        assert_eq!("done", outcome.content, "{version:?}");
        assert!(!outcome.is_error, "{version:?}");
    }
}

#[test]
fn host_tool_results_honor_the_configured_byte_limit() {
    let call_id = ToolCallId::new("q-call").expect("call id");
    let result = json!({"toolCallId": "q-call", "content": "x".repeat(8)});
    let outcome = parse_host_tool_result(&result, &call_id, 4, RichTextOverflow::Truncate)
        .expect_err("oversized text is refused");
    assert!(matches!(outcome, trogonai_harness_contracts::ToolError::Failed(_)));
}

#[test]
fn hosted_rich_text_limit_matches_plain_text_for_terminal_results() {
    let call_id = ToolCallId::new("q-call").expect("call id");
    let limit = trogonai_harness_tooling::OutputLimit::MIN_CONFIGURED_BYTES;
    let parse = |text: &str, overflow| {
        let result = json!({
            "toolCallId": call_id.as_str(), "contentType": "rich", "terminal": true,
            "content": json!({"text": text, "images": []}).to_string()
        });
        parse_host_tool_result(&result, &call_id, limit, overflow)
    };
    let exact = "é".repeat(limit / 2);
    let accepted = parse(&exact, RichTextOverflow::Reject).expect("exact limit");
    assert_eq!(accepted.content, exact);
    assert!(!accepted.is_error);

    let oversized = format!("{exact}!");
    let plain = json!({"toolCallId": call_id.as_str(), "content": oversized, "terminal": true});
    for result in [
        parse_host_tool_result(&plain, &call_id, limit, RichTextOverflow::Reject),
        parse(&oversized, RichTextOverflow::Reject),
    ] {
        assert!(matches!(result, Err(ToolError::Failed(_))));
    }
    let ordinary = parse(&oversized, RichTextOverflow::Truncate).expect("ordinary ACP truncates");
    assert!(ordinary.content.contains("tool result truncated"));
    assert!(!ordinary.is_error);
}

#[test]
fn host_tool_results_must_echo_the_requested_call_identity() {
    let call_id = ToolCallId::new("q-call").expect("call id");
    let parse = |value: &serde_json::Value| parse_host_tool_result(value, &call_id, 4096, RichTextOverflow::Truncate);
    let missing = parse(&json!({"content": "done"})).expect_err("a missing identity is refused");
    let stale = parse(&json!({"toolCallId": "call-old", "content": "done"})).expect_err("a stale identity is refused");

    let missing_mismatch = bind_result_to_call(&call_id, "").expect_err("an empty identity does not bind");
    let stale_mismatch = bind_result_to_call(&call_id, "call-old").expect_err("a stale identity does not bind");
    assert!(
        matches!(&missing, trogonai_harness_contracts::ToolError::Failed(message) if *message == format!("{missing_mismatch}"))
    );
    assert!(
        matches!(&stale, trogonai_harness_contracts::ToolError::Failed(message) if *message == format!("{stale_mismatch}"))
    );
}

#[test]
fn native_registry_includes_subagent_when_child_store_is_open() {
    let handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store();
    let provider = Arc::clone(&handles.subagent_provider);
    let active = ActiveToolSet::for_turn(&handles, Some(&provider)).expect("active tools");
    assert!(
        active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "subagent")
    );
}

#[test]
fn native_registry_omits_subagent_without_a_child_store() {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");
    let provider = Arc::clone(&handles.subagent_provider);
    let active = ActiveToolSet::for_turn(&handles, Some(&provider)).expect("active tools");
    assert!(
        !active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "subagent")
    );
}

#[test]
fn native_registry_omits_subagent_when_no_provider_is_passed() {
    let handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store();
    let active = ActiveToolSet::for_turn(&handles, None).expect("active tools");
    assert!(
        !active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "subagent")
    );
}

#[test]
fn host_tool_manifests_replace_the_native_subagent_tool() {
    let manifest = json!([{
        "name": "lookup",
        "description": "Lookup",
        "inputSchema": {"type": "object"}
    }]);
    let handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store();
    let mut connection = handles.connection.borrow_mut();
    connection.host_tools_manifest = Some(manifest);
    drop(connection);
    let provider = Arc::clone(&handles.subagent_provider);
    let active = ActiveToolSet::for_turn(&handles, Some(&provider)).expect("active tools");
    assert!(
        active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "lookup")
    );
    assert!(
        !active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "subagent")
    );
}

#[test]
fn native_registry_adds_subagent_without_dropping_existing_tools() {
    let handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store();
    let before = handles.cfg.active_tools().tools().count();
    let provider = Arc::clone(&handles.subagent_provider);
    let active = ActiveToolSet::for_turn(&handles, Some(&provider)).expect("active tools");
    // shell, shell_session and subagent.
    assert_eq!(active.registry.tools().count(), before + 3);
    assert!(
        active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "subagent")
    );
}

#[test]
fn native_registry_adds_shell_when_native_tools_are_allowed() {
    let handles = crate::prompt::subagent_test_support::prompt_handles_with_subagent_store();
    let active = ActiveToolSet::for_turn(&handles, None).expect("active tools");
    assert!(
        active.registry.tools().any(|tool| tool.spec().name.as_str() == "shell"),
        "a native turn registers shell alongside the launch's other native tools"
    );
    assert!(
        active
            .registry
            .tools()
            .any(|tool| tool.spec().name.as_str() == "shell_session"),
        "shell_session is registered wherever shell is"
    );
}

#[test]
fn a_launch_of_composed_tools_only_offers_nothing_beside_them() {
    let mut state = crate::fixture::server_state_over(OfflineTransport, Collected::default());
    std::rc::Rc::get_mut(&mut state.cfg)
        .expect("the launch is not shared yet")
        .composed_tools_only = true;
    state.active_session = Some(active_session());
    let clock: Arc<dyn trogonai_harness_host::Clock> = Arc::new(trogonai_harness_host::memory::FixedClock::new());
    let timer: Arc<dyn trogonai_harness_host::Timer> = Arc::new(trogonai_harness_host::memory::FixedTimer::on(
        trogonai_harness_host::memory::FixedClock::new(),
    ));
    state.connection.borrow_mut().subagent_store = Some(
        crate::prompt::subagent_test_support::test_subagent_session_store(&clock, &timer),
    );
    let handles = state.prompt_handles().expect("a session to run in");
    let provider = Arc::clone(&handles.subagent_provider);
    let composed: Vec<String> = handles
        .cfg
        .active_tools()
        .tools()
        .map(|tool| tool.spec().name.as_str().to_owned())
        .collect();

    let active = ActiveToolSet::for_turn(&handles, Some(&provider)).expect("active tools");

    let offered: Vec<String> = active
        .registry
        .tools()
        .map(|tool| tool.spec().name.as_str().to_owned())
        .collect();
    assert_eq!(composed, offered);
    assert!(active.native_mcp.is_none());
}

#[test]
fn tool_call_params_keep_the_wire_key_order() {
    let input: serde_json::Value = serde_json::from_str(r#"{"a":1}"#).expect("input literal");
    let params = tool_call_params("s-1", "c-1", "lookup", input);

    assert_eq!(
        r#"{"sessionId":"s-1","toolCallId":"c-1","name":"lookup","input":{"a":1}}"#,
        params.to_string()
    );
}

/// Rebinding that records each root it is asked for, and refuses every one
/// when `refuse` is set.
#[derive(Default)]
struct RecordingWorkspaceTools {
    roots: std::sync::Mutex<Vec<PathBuf>>,
    refuse: bool,
}

impl WorkspaceTools for RecordingWorkspaceTools {
    fn rooted_at(&self, registry: &Registry, root: &Path) -> Result<Registry, WorkspaceToolsUnavailableError> {
        self.roots.lock().expect("roots").push(root.to_path_buf());
        if self.refuse {
            return Err(WorkspaceToolsUnavailableError {
                root: root.display().to_string(),
                reason: "refused".to_owned(),
            });
        }
        Ok(registry.clone())
    }
}

const LAUNCH_ROOT: &str = "/work/launch";

/// Prompt handles for a session working at `session_root`, on a launch whose
/// file tools were admitted to [`LAUNCH_ROOT`] and are rebound by `tools`.
fn handles_at(session_root: &str, tools: Arc<RecordingWorkspaceTools>) -> PromptHandles<OfflineTransport> {
    let tools: Arc<dyn WorkspaceTools> = tools;
    let cfg = crate::fixture::launch_config().with_workspace_tools(tools, PathBuf::from(LAUNCH_ROOT));
    let mut state = crate::server::ServerState::new(cfg, Box::new(Collected::default()), crate::fixture::server_host());
    state.active_session = Some(active_session());
    state.connection.borrow_mut().workspace_root = Some(WorkspaceRoot::new(session_root).expect("an absolute root"));
    state.prompt_handles().expect("a session to run in")
}

#[test]
fn a_session_opened_elsewhere_gets_the_file_tools_rebound_at_its_own_root() {
    let tools = Arc::new(RecordingWorkspaceTools::default());
    let handles = handles_at("/work/session", Arc::clone(&tools));

    ActiveToolSet::for_turn(&handles, None).expect("active tools");

    assert_eq!(*tools.roots.lock().expect("roots"), [PathBuf::from("/work/session")]);
}

#[test]
fn a_session_working_where_the_launch_began_keeps_the_launch_s_tools() {
    let tools = Arc::new(RecordingWorkspaceTools::default());
    let handles = handles_at(LAUNCH_ROOT, Arc::clone(&tools));

    ActiveToolSet::for_turn(&handles, None).expect("active tools");

    assert!(tools.roots.lock().expect("roots").is_empty());
}

#[test]
fn a_session_whose_root_cannot_be_served_gets_no_turn() {
    let tools = Arc::new(RecordingWorkspaceTools {
        refuse: true,
        ..RecordingWorkspaceTools::default()
    });
    let handles = handles_at("/work/session", tools);

    let Err(error) = ActiveToolSet::for_turn(&handles, None) else {
        panic!("no tools at a root they cannot reach");
    };

    assert!(matches!(error, ActiveToolsError::WorkspaceTools(_)));
}
