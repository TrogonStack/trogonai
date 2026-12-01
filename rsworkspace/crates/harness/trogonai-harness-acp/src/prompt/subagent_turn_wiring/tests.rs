use std::cell::RefCell;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use trogonai_harness_agent::parallel_execution::{
    ParallelAttemptObserver, ParallelGroupRunner, ParallelRun, ParallelToolAttempt, run_parallel_read_only_calls,
};
use trogonai_harness_agent::runtime_deps::ToolExecutor;
use trogonai_harness_agent::tool_contracts::ToolExecutionRequest;
use trogonai_harness_host::memory::{GatedTransport, RequestGate, ScriptedReply, ScriptedTransport, SequentialEntropy};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_tooling::command_admission::ToolExecutionAuthority;
use trogonai_harness_types::{ToolCall, ToolCallId, ToolLifecycleId, ToolName, TurnId};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::jsonrpc::FrameSink;
use crate::prompt::handle_prompt::SharedTurn;

use crate::prompt::subagent_test_support::{
    MISSING_CHILD, PROJECT, bound_shared_turn_state, bound_shared_turn_state_over, configure_tool_call,
    create_tool_call, inspect_tool_call, inspect_tool_call_with_sections, lifecycle_close_tool_call,
    lifecycle_reopen_tool_call, lifecycle_resume_tool_call, lifecycle_tool_call, message_tool_call,
    milestone_tool_call, persistent_create_tool_call, prompt_handles_with_subagent_tool_over,
    relationship_detach_tool_call, subagent_call,
};
use futures_executor::block_on;
use trogonai_harness_subagent::SubagentProvider;

fn subagent_request<'a>(
    call: trogonai_harness_types::ToolCall,
    session_grants: &'a SessionGrants,
    lifecycle_id: Option<ToolLifecycleId>,
) -> ToolExecutionRequest<'a> {
    let mut request = ToolExecutionRequest::new(call, ToolExecutionAuthority::Ordinary, session_grants, &[], 8192);
    request.lifecycle_id = lifecycle_id;
    request
}

#[test]
fn shared_turn_clears_invocation_after_a_failed_subagent_call() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = inspect_tool_call(MISSING_CHILD, "call-fail");
    let call_id = ToolCallId::new("call-fail").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    let request = subagent_request(call, &session_grants, Some(lifecycle_id));
    let _ = block_on(shared.execute(request));
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn shared_turn_inspect_subagent_call_finishes_without_host_unavailable() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = inspect_tool_call(MISSING_CHILD, "call-inspect");
    let call_id = ToolCallId::new("call-inspect").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    let request = subagent_request(call, &session_grants, Some(lifecycle_id));
    let result = block_on(shared.execute(request));
    assert!(result.is_ok(), "inspect calls return a tool result, not a run error");
    let body = &result.expect("a tool result").model_output;
    assert!(
        !body.contains("host_unavailable"),
        "bound host should answer inspect: {body}"
    );
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_synthesizes_a_lifecycle_id_when_one_is_missing() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = inspect_tool_call(MISSING_CHILD, "call-no-id");
    let call_id = ToolCallId::new("call-no-id").expect("a tool call id");
    let request = subagent_request(call, &session_grants, None);
    let _ = block_on(shared.execute(request));
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn bind_invocation_before_shared_execute_leaves_no_stale_completion() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let call_id = ToolCallId::new("call-pending").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    provider.bind_invocation(&subagent_call(), lifecycle_id);
    let session_grants = SessionGrants::new();
    let call = inspect_tool_call(MISSING_CHILD, "call-pending");
    let request = subagent_request(call, &session_grants, None);
    let _ = block_on(shared.execute(request));
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn shared_turn_create_command_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = create_tool_call("review auth flow", "call-create");
    let call_id = ToolCallId::new("call-create").expect("a tool call id");
    let request = subagent_request(call, &session_grants, None);
    let result = block_on(shared.execute(request));
    assert!(result.is_ok(), "create calls return a tool result");
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_clear_turn_after_execute_leaves_provider_unbound() {
    let (turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = inspect_tool_call(MISSING_CHILD, "call-clear-turn");
    let request = subagent_request(call, &session_grants, None);
    let _ = block_on(shared.execute(request));
    provider.clear_turn();
    let outcome = block_on(provider.execute(
        &crate::prompt::subagent_test_support::inspect_command(MISSING_CHILD),
        &ToolCallId::new("call-after-clear").expect("a tool call id"),
        None,
    ));
    assert!(
        matches!(
            outcome.report,
            trogonai_harness_subagent::outcome::OutcomeReport::Refused { .. }
        ),
        "a cleared turn refuses later calls"
    );
    let _ = turn;
}

#[test]
fn shared_turn_lifecycle_cancel_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = lifecycle_tool_call(MISSING_CHILD, "call-lifecycle");
    let call_id = ToolCallId::new("call-lifecycle").expect("a tool call id");
    let request = subagent_request(call, &session_grants, None);
    let result = block_on(shared.execute(request));
    assert!(result.is_ok(), "lifecycle calls return a tool result");
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_run_action_subagent_call_finishes() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = subagent_call();
    let call_id = call.id.clone();
    let request = subagent_request(call, &session_grants, None);
    let result = block_on(shared.execute(request));
    assert!(result.is_ok(), "legacy run calls return a tool result");
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_inspect_with_lifecycle_id_clears_invocation() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = inspect_tool_call(MISSING_CHILD, "call-lifecycle-id");
    let call_id = ToolCallId::new("call-lifecycle-id").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    let request = subagent_request(call, &session_grants, Some(lifecycle_id));
    let _ = block_on(shared.execute(request));
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn shared_turn_message_send_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = message_tool_call(MISSING_CHILD, "check auth", "call-message");
    let call_id = ToolCallId::new("call-message").expect("a tool call id");
    let request = subagent_request(call, &session_grants, None);
    let result = block_on(shared.execute(request));
    assert!(result.is_ok(), "message calls return a tool result");
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_configure_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = configure_tool_call(MISSING_CHILD, "call-configure");
    let call_id = ToolCallId::new("call-configure").expect("a tool call id");
    let request = subagent_request(call, &session_grants, None);
    let result = block_on(shared.execute(request));
    assert!(result.is_ok(), "configure calls return a tool result");
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_lifecycle_resume_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = lifecycle_resume_tool_call(MISSING_CHILD, "call-resume");
    let call_id = ToolCallId::new("call-resume").expect("a tool call id");
    let request = subagent_request(call, &session_grants, None);
    let result = block_on(shared.execute(request));
    assert!(result.is_ok(), "resume calls return a tool result");
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_clear_invocation_after_execute_resets_completion() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let bind_call_id = ToolCallId::new("call-clear-invocation").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), bind_call_id.clone());
    provider.bind_invocation(&subagent_call(), lifecycle_id);
    let session_grants = SessionGrants::new();
    let call = inspect_tool_call(MISSING_CHILD, "call-clear-invocation");
    let request = subagent_request(call, &session_grants, None);
    let _ = block_on(shared.execute(request));
    provider.clear_invocation(&bind_call_id);
    assert!(provider.take_completion(&bind_call_id).is_none());
}

#[test]
fn shared_turn_run_action_with_lifecycle_id_finishes() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = subagent_call();
    let call_id = ToolCallId::new("q-call").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    let request = subagent_request(call, &session_grants, Some(lifecycle_id));
    let result = block_on(shared.execute(request));
    assert!(result.is_ok(), "legacy run calls return a tool result");
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_lifecycle_close_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = lifecycle_close_tool_call(MISSING_CHILD, "call-close");
    let call_id = ToolCallId::new("call-close").expect("a tool call id");
    let result = block_on(shared.execute(subagent_request(call, &session_grants, None)));
    assert!(result.is_ok());
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_lifecycle_reopen_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = lifecycle_reopen_tool_call(MISSING_CHILD, "call-reopen");
    let call_id = ToolCallId::new("call-reopen").expect("a tool call id");
    let result = block_on(shared.execute(subagent_request(call, &session_grants, None)));
    assert!(result.is_ok());
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_relationship_detach_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = relationship_detach_tool_call(MISSING_CHILD, "call-detach");
    let call_id = ToolCallId::new("call-detach").expect("a tool call id");
    let result = block_on(shared.execute(subagent_request(call, &session_grants, None)));
    assert!(result.is_ok());
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_milestone_message_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = milestone_tool_call("auth reviewed", "call-milestone");
    let call_id = ToolCallId::new("call-milestone").expect("a tool call id");
    let result = block_on(shared.execute(subagent_request(call, &session_grants, None)));
    assert!(result.is_ok());
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_persistent_create_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = persistent_create_tool_call("stay ready", "call-persistent");
    let call_id = ToolCallId::new("call-persistent").expect("a tool call id");
    let result = block_on(shared.execute(subagent_request(call, &session_grants, None)));
    assert!(result.is_ok());
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_inspect_messages_section_reaches_the_host() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = inspect_tool_call_with_sections(MISSING_CHILD, &["status", "messages"], "call-messages-section");
    let call_id = ToolCallId::new("call-messages-section").expect("a tool call id");
    let result = block_on(shared.execute(subagent_request(call, &session_grants, None)));
    assert!(result.is_ok());
    assert!(!result.expect("a tool result").model_output.contains("host_unavailable"));
    let _ = provider.take_completion(&call_id);
}

#[test]
fn shared_turn_create_with_lifecycle_id_clears_invocation() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = create_tool_call("review auth", "call-create-lifecycle");
    let call_id = ToolCallId::new("call-create-lifecycle").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    let _ = block_on(shared.execute(subagent_request(call, &session_grants, Some(lifecycle_id))));
    assert!(provider.take_completion(&call_id).is_none());
}

#[test]
fn shared_turn_configure_with_lifecycle_id_clears_invocation() {
    let (_turn, shared, _host, provider) = bound_shared_turn_state();
    let session_grants = SessionGrants::new();
    let call = configure_tool_call(MISSING_CHILD, "call-configure-lifecycle");
    let call_id = ToolCallId::new("call-configure-lifecycle").expect("a tool call id");
    let lifecycle_id = ToolLifecycleId::new(TurnId::new(1), call_id.clone());
    let _ = block_on(shared.execute(subagent_request(call, &session_grants, Some(lifecycle_id))));
    assert!(provider.take_completion(&call_id).is_none());
}

const CHILD_DONE_TURN: &str = concat!(
    "data: {\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"done\"}\n\n",
    "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n",
    "data: [DONE]\n\n",
);

type HeldScript = GatedTransport<Arc<ScriptedTransport>>;

fn held_child_turns(gate: &Arc<RequestGate>, count: usize) -> HeldScript {
    let script = (0..count).fold(ScriptedTransport::new(), |script, _| {
        script.answering(ScriptedReply::new(200).body(CHILD_DONE_TURN.as_bytes()))
    });
    GatedTransport::new(Arc::new(script), Arc::clone(gate))
}

fn named_create_call(call_id: &str, name: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(call_id).expect("a tool call id"),
        ToolName::new("subagent").expect("a tool name"),
        format!(r#"{{"command":{{"create":{{"name":"{name}","mode":"one_off","prompt":"review {name}"}}}}}}"#),
    )
}

/// One terminal tool row the client was sent, and how many gated child
/// requests were still parked inside the host when it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TerminalRow {
    call: String,
    status: String,
    parked_requests: usize,
}

impl TerminalRow {
    fn new(call: &str, status: &str, parked_requests: usize) -> Self {
        Self {
            call: call.to_owned(),
            status: status.to_owned(),
            parked_requests,
        }
    }
}

/// Records every terminal tool row as the client receives it.
#[derive(Clone)]
struct TerminalRows {
    gate: Arc<RequestGate>,
    rows: Arc<Mutex<Vec<TerminalRow>>>,
}

impl TerminalRows {
    fn new(gate: &Arc<RequestGate>) -> Self {
        Self {
            gate: Arc::clone(gate),
            rows: Arc::default(),
        }
    }

    fn written(&self) -> Vec<TerminalRow> {
        self.rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl FrameSink for TerminalRows {
    fn send(&mut self, frame: &str) -> Result<(), String> {
        let frame: serde_json::Value = serde_json::from_str(frame).map_err(|e| e.to_string())?;
        let update = &frame["params"]["update"];
        let status = update["status"].as_str().unwrap_or_default();
        if update["sessionUpdate"] == "tool_call_update" && matches!(status, "completed" | "failed") {
            self.rows
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(TerminalRow::new(
                    update["toolCallId"].as_str().unwrap_or_default(),
                    status,
                    self.gate.held(),
                ));
        }
        Ok(())
    }
}

struct GatedTurn {
    shared: SharedTurn<HeldScript>,
    provider: Arc<crate::prompt::subagent_provider::AcpSubagentProvider>,
    cancel: trogonai_harness_host::CancelToken,
    rows: TerminalRows,
    _turn: Rc<RefCell<crate::prompt::context::AcpContext<HeldScript>>>,
    _host: Option<Rc<crate::prompt::subagent_host::SubagentHostBundle<HeldScript>>>,
}

fn gated_turn(gate: &Arc<RequestGate>, child_turns: usize) -> GatedTurn {
    let rows = TerminalRows::new(gate);
    let mut handles = prompt_handles_with_subagent_tool_over(held_child_turns(gate, child_turns), rows.clone());
    Rc::get_mut(&mut handles.host).expect("an unshared host").entropy = Arc::new(SequentialEntropy::new());
    handles.workspace_root = Some(WorkspaceRoot::new(PROJECT).expect("a workspace root"));
    let cancel = handles.session.cancel_token.clone();
    let (turn, shared, host, provider) = bound_shared_turn_state_over(handles);
    GatedTurn {
        shared,
        provider,
        cancel,
        rows,
        _turn: turn,
        _host: host,
    }
}

/// One call's answer as the group hands it on, with how many gated child
/// requests were still parked inside the host at that moment.
#[derive(Debug, PartialEq, Eq)]
struct Settlement {
    call: String,
    parked_requests: usize,
    error_code: Option<String>,
}

impl Settlement {
    fn new(call: &str, parked_requests: usize, error_code: Option<&str>) -> Self {
        Self {
            call: call.to_owned(),
            parked_requests,
            error_code: error_code.map(str::to_owned),
        }
    }
}

struct Settlements<'a> {
    gate: &'a RequestGate,
    on_fast: Box<dyn Fn() + 'a>,
    seen: RefCell<Vec<Settlement>>,
}

impl<'a> Settlements<'a> {
    fn new(gate: &'a RequestGate, on_fast: impl Fn() + 'a) -> Self {
        Self {
            gate,
            on_fast: Box::new(on_fast),
            seen: RefCell::default(),
        }
    }
}

impl ParallelAttemptObserver for Settlements<'_> {
    fn observe(&self, call: &ToolCall, attempt: &ParallelToolAttempt, _index: usize) {
        let output: serde_json::Value = serde_json::from_str(
            &attempt
                .completed()
                .expect("the call settled with a result")
                .execution
                .model_output,
        )
        .expect("a JSON tool result");
        self.seen.borrow_mut().push(Settlement::new(
            call.id.as_str(),
            self.gate.held(),
            output["error_code"].as_str(),
        ));
        if call.id.as_str() == "call-fast" {
            (self.on_fast)();
        }
    }
}

fn group_runner<'a>(shared: &'a SharedTurn<HeldScript>, session_grants: &'a SessionGrants) -> ParallelGroupRunner<'a> {
    ParallelGroupRunner {
        executor: shared,
        turn: TurnId::new(1),
        root_user_intent_context: "",
        current_turn_messages: &[],
        session_grants,
        advertised_dynamic_tool_names: &[],
        advertised_mcp_bindings: &[],
        max_tool_result_bytes: 8192,
        classification_complete: &[],
        telemetry: None,
    }
}

fn settled_ids(run: &ParallelRun) -> Vec<String> {
    run.attempts()
        .iter()
        .map(|attempt| {
            attempt
                .completed()
                .expect("neither call was stopped")
                .call_id
                .as_str()
                .to_owned()
        })
        .collect()
}

#[test]
fn a_fast_child_row_reaches_the_client_while_its_sibling_is_parked_inside_the_host() {
    let gate = RequestGate::holding("review storage-auditor");
    let turn = gated_turn(&gate, 2);
    let calls = [
        named_create_call("call-slow", "storage-auditor"),
        named_create_call("call-fast", "auth-inspector"),
    ];
    let session_grants = SessionGrants::new();
    let runner = group_runner(&turn.shared, &session_grants);
    let settlements = Settlements::new(&gate, || gate.open());

    let run = futures_executor::block_on(run_parallel_read_only_calls(
        &calls,
        &runner,
        Some(&turn.cancel),
        Some(&settlements),
    ));

    assert_eq!(
        turn.rows.written(),
        [
            TerminalRow::new("call-fast", "completed", 1),
            TerminalRow::new("call-slow", "completed", 0),
        ],
        "the fast call's row is written while the slow child's model request is parked \
             inside the host, and each call gets exactly one terminal row"
    );
    assert_eq!(
        *settlements.seen.borrow(),
        [
            Settlement::new("call-fast", 1, None),
            Settlement::new("call-slow", 0, None),
        ]
    );
    assert_eq!(
        settled_ids(&run),
        ["call-slow", "call-fast"],
        "results stay in call order"
    );
    for call in &calls {
        assert!(turn.provider.take_completion(&call.id).is_none());
    }
}

#[test]
fn cancelling_mid_group_settles_the_parked_child_once_and_only_after_it_stops() {
    let gate = RequestGate::holding("review storage-auditor");
    let turn = gated_turn(&gate, 1);
    let calls = [
        named_create_call("call-slow", "storage-auditor"),
        named_create_call("call-fast", "auth-inspector"),
    ];
    let session_grants = SessionGrants::new();
    let runner = group_runner(&turn.shared, &session_grants);
    let settlements = Settlements::new(&gate, || turn.cancel.cancel());

    let run = futures_executor::block_on(run_parallel_read_only_calls(
        &calls,
        &runner,
        Some(&turn.cancel),
        Some(&settlements),
    ));

    let rows = turn.rows.written();
    assert_eq!(
        rows.iter()
            .map(|row| (row.call.as_str(), row.parked_requests))
            .collect::<Vec<_>>(),
        [("call-fast", 1), ("call-slow", 0)],
        "cancel lands while the slow child is parked, and that call's single terminal row \
             is written only once its child's request is gone"
    );
    assert_eq!(
        *settlements.seen.borrow(),
        [
            Settlement::new("call-fast", 1, None),
            Settlement::new("call-slow", 0, Some("child_cancelled")),
        ]
    );
    assert_eq!(
        settled_ids(&run),
        ["call-slow", "call-fast"],
        "results stay in call order"
    );
    for call in &calls {
        assert!(turn.provider.take_completion(&call.id).is_none());
    }
}
