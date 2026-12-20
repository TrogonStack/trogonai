use std::path::PathBuf;
use std::sync::Arc;

use futures_executor::block_on;
use trogonai_harness_contracts::{
    AllowAll, ExecutionFailure, PermissionMode, Tool, ToolContext, ToolError, ToolOutcome, TurnEnding,
};
use trogonai_harness_host::memory::{MemoryFileSystem, memory_host};
use trogonai_harness_mcp::call_result::{CallResult, CallStatus};
use trogonai_harness_mcp::runtime::{DynamicToolCaller, RuntimeError};
use trogonai_harness_types::{SessionId, ToolCall, ToolCallId, ToolImage, ToolName, ToolStatus, TurnId};

use super::{Resolution, resolve, unsupported_tool_message};
use crate::dispatch::Dispatcher;
use crate::registry::Registry;

struct Answering(Result<Option<CallResult>, RuntimeError>);

#[async_trait::async_trait(?Send)]
impl DynamicToolCaller for Answering {
    async fn call(&self, _name: &str, _arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        self.0.clone()
    }
}

fn caller(answer: Result<Option<CallResult>, RuntimeError>) -> Arc<dyn DynamicToolCaller> {
    Arc::new(Answering(answer))
}

fn succeeding() -> Arc<dyn DynamicToolCaller> {
    caller(Ok(Some(CallResult {
        model_output: "mcp ok".to_owned(),
        ..CallResult::default()
    })))
}

fn context() -> ToolContext {
    ToolContext {
        cancel: trogonai_harness_host::cancel::CancelToken::new(),
        trace_parent: None,
        host: memory_host(MemoryFileSystem::new()),
        session_id: SessionId::new("s1").expect("static session id"),
        call_id: ToolCallId::new("c1").expect("static call id"),
        mode: PermissionMode::Auto,
        workspace_roots: vec![PathBuf::from("/w")],
        home: None,
        tool_result_store: None,
    }
}

fn registered(answer: Result<Option<CallResult>, RuntimeError>) -> super::DynamicMcpTool {
    match resolve(&["mcp_fs_read"], Some(&caller(answer)), "mcp_fs_read") {
        Resolution::Registered(tool) => *tool,
        other => panic!("expected a registered tool, got {other:?}"),
    }
}

fn ran(answer: Result<Option<CallResult>, RuntimeError>) -> Result<String, ToolError> {
    ran_outcome(answer).map(|outcome| outcome.content)
}

fn ran_outcome(answer: Result<Option<CallResult>, RuntimeError>) -> Result<ToolOutcome, ToolError> {
    let tool = registered(answer);
    block_on(tool.call(serde_json::json!({"path": "README.md"}), &context()))
}

fn dispatched(answer: Result<Option<CallResult>, RuntimeError>) -> crate::DispatchOutcome {
    #[allow(
        clippy::arc_with_non_send_sync,
        reason = "the dispatcher and dynamic caller are shared only within this single-threaded test"
    )]
    let registry = Registry::new()
        .with(Arc::new(registered(answer)))
        .expect("one uniquely named tool");
    let dispatcher = Dispatcher::new(registry, Arc::new(AllowAll));
    let call = ToolCall::local(
        ToolCallId::new("dynamic-call").expect("a static call id"),
        ToolName::new("mcp_fs_read").expect("a static tool name"),
        r#"{"path":"README.md"}"#.to_owned(),
    );
    block_on(dispatcher.dispatch(&call, &context()))
}

fn failed(error: ToolError) -> String {
    match error {
        ToolError::Failed(message) => message,
        other => panic!("expected a plain failure, got {other:?}"),
    }
}

#[test]
fn dynamic_resolution_tells_unselected_apart_from_unsupported() {
    let caller = succeeding();

    assert!(matches!(
        resolve(&["mcp_fs_read"], Some(&caller), "mcp_other"),
        Resolution::NotSelected,
    ));
    assert!(matches!(
        resolve(&["mcp_fs_read"], None, "mcp_fs_read"),
        Resolution::Unsupported,
    ));
    assert!(matches!(
        resolve(&["mcp_fs_read"], Some(&caller), "mcp_fs_read"),
        Resolution::Registered(_),
    ));
}

#[test]
fn a_resolved_dynamic_tool_answers_what_the_runtime_answered() {
    assert_eq!(
        ran(Ok(Some(CallResult {
            model_output: "mcp ok".to_owned(),
            ..CallResult::default()
        })))
        .expect("a successful call"),
        "mcp ok",
    );
}

#[test]
fn a_runtime_with_no_such_tool_is_a_name_nothing_answers_to() {
    assert_eq!(
        failed(ran(Ok(None)).expect_err("no such tool")),
        unsupported_tool_message("mcp_fs_read"),
    );
}

#[test]
fn a_tool_that_reported_its_own_failure_says_so_in_its_own_words() {
    for status in [CallStatus::ToolFailure, CallStatus::ProtocolFailure] {
        assert_eq!(
            failed(
                ran(Ok(Some(CallResult {
                    model_output: "the path does not exist".to_owned(),
                    status,
                    ..CallResult::default()
                })))
                .expect_err("a failing call"),
            ),
            "the path does not exist",
            "for {status:?}",
        );
    }
}

#[test]
fn a_successful_dynamic_tool_delivers_images_as_a_rich_success() {
    let outcome = ran_outcome(Ok(Some(CallResult {
        model_output: "image ready".to_owned(),
        images: vec![ToolImage {
            data: "encoded".to_owned(),
            mime_type: "image/png".to_owned(),
        }],
        ..CallResult::default()
    })))
    .expect("a successful rich call");

    assert_eq!(outcome.content, "image ready");
    assert_eq!(outcome.images.len(), 1);
    assert!(!outcome.is_error);
}

#[test]
fn a_failed_dynamic_tool_keeps_images_and_marks_the_rich_outcome_as_error() {
    let outcome = ran_outcome(Ok(Some(CallResult {
        model_output: "partial image result".to_owned(),
        images: vec![ToolImage {
            data: "encoded".to_owned(),
            mime_type: "image/png".to_owned(),
        }],
        status: CallStatus::ToolFailure,
        ..CallResult::default()
    })))
    .expect("a rich failure is still an outcome");

    assert_eq!(outcome.images.len(), 1);
    assert!(outcome.is_error);
}

#[test]
fn dispatch_preserves_rich_images_and_uses_the_mcp_status() {
    for status in [
        CallStatus::Success,
        CallStatus::ToolFailure,
        CallStatus::ProtocolFailure,
        CallStatus::InputRequired,
    ] {
        let outcome = dispatched(Ok(Some(CallResult {
            model_output: "image result".to_owned(),
            images: vec![ToolImage {
                data: "encoded".to_owned(),
                mime_type: "image/png".to_owned(),
            }],
            status,
            ..CallResult::default()
        })));

        assert_eq!(
            outcome.status,
            if status == CallStatus::Success {
                ToolStatus::Success
            } else {
                ToolStatus::Error
            },
            "for {status:?}"
        );
        assert_eq!(outcome.images.len(), 1, "for {status:?}");
    }
}

#[test]
fn a_server_waiting_on_an_answer_ends_the_turn() {
    let error = ran(Ok(Some(CallResult {
        model_output: "{\"resultType\":\"input_required\"}".to_owned(),
        status: CallStatus::InputRequired,
        ..CallResult::default()
    })))
    .expect_err("a call that is waiting");

    match error {
        ToolError::Reported { message, observations } => {
            assert_eq!(message, "{\"resultType\":\"input_required\"}");
            assert_eq!(observations.turn_ending, Some(TurnEnding::McpInputRequired));
            assert_eq!(TurnEnding::McpInputRequired.detail(), "McpInputRequired");
        }
        other => panic!("expected a reported failure, got {other:?}"),
    }
}

#[test]
fn a_runtime_that_could_not_call_at_all_reads_back_as_an_execution_failure() {
    assert_eq!(
        failed(ran(Err(RuntimeError::failed("McpInputTimedOut"))).expect_err("a runtime that failed"),),
        ExecutionFailure::from_error_name(
            ToolName::new("mcp_fs_read").expect("a static tool name"),
            "McpInputTimedOut",
        )
        .to_json(),
    );
}

/// Remembers the `traceparent` and idempotency key each call was made with.
#[derive(Default)]
struct Remembering(std::sync::Mutex<Vec<(Option<String>, Option<String>)>>);

#[async_trait::async_trait(?Send)]
impl DynamicToolCaller for Remembering {
    async fn call(&self, _name: &str, _arguments_json: &str) -> Result<Option<CallResult>, RuntimeError> {
        unreachable!("a tool calls through call_with_meta")
    }

    async fn call_with_meta(
        &self,
        _name: &str,
        _arguments_json: &str,
        _access: trogonai_harness_mcp::runtime::Access<'_>,
        meta: trogonai_harness_mcp::runtime::CallMeta<'_>,
    ) -> Result<Option<CallResult>, RuntimeError> {
        self.0.lock().expect("not poisoned").push((
            meta.traceparent.map(str::to_owned),
            meta.idempotency_key.map(str::to_owned),
        ));
        Ok(Some(CallResult {
            model_output: "ok".to_owned(),
            ..CallResult::default()
        }))
    }
}

#[test]
fn an_mcp_tool_hands_its_server_the_calls_span_as_traceparent() {
    const SPAN: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
    let remembering = Arc::new(Remembering::default());
    let shared: Arc<dyn DynamicToolCaller> = remembering.clone();
    let Resolution::Registered(tool) = resolve(&["mcp_fs_read"], Some(&shared), "mcp_fs_read") else {
        panic!("a registered tool");
    };
    let span = trogonai_harness_telemetry::SpanContext::from_traceparent(SPAN).ok();

    block_on(tool.call(serde_json::json!({}), &context().with_trace_parent(span))).expect("the call succeeds");
    block_on(tool.call(serde_json::json!({}), &context())).expect("the call succeeds");

    let traceparents: Vec<_> = remembering
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .map(|(traceparent, _)| traceparent.clone())
        .collect();
    assert_eq!(traceparents, [Some(SPAN.to_owned()), None]);
}

#[test]
fn an_mcp_tool_gives_its_server_one_idempotency_key_per_call() {
    let remembering = Arc::new(Remembering::default());
    let shared: Arc<dyn DynamicToolCaller> = remembering.clone();
    let Resolution::Registered(tool) = resolve(&["mcp_fs_read"], Some(&shared), "mcp_fs_read") else {
        panic!("a registered tool");
    };
    let first = context();
    let other = first.for_call(trogonai_harness_types::ToolCallId::new("another-call").unwrap());

    block_on(tool.call(serde_json::json!({}), &first)).expect("the call succeeds");
    block_on(tool.call(serde_json::json!({}), &first)).expect("the rerun succeeds");
    block_on(tool.call(serde_json::json!({}), &other)).expect("the other call succeeds");

    let keys: Vec<_> = remembering
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .map(|(_, key)| key.clone().expect("every call has a key"))
        .collect();
    assert_eq!(keys[0], keys[1], "a rerun of one call keeps its key");
    assert_ne!(keys[0], keys[2], "another call gets another key");
    assert!(
        !keys[0].contains(first.session_id.as_str()),
        "the key does not reveal the session"
    );
}

fn keys_of(remembering: &Remembering) -> Vec<String> {
    remembering
        .0
        .lock()
        .expect("not poisoned")
        .iter()
        .map(|(_, key)| key.clone().expect("every call has a key"))
        .collect()
}

fn tool_for(shared: &Arc<dyn DynamicToolCaller>) -> super::DynamicMcpTool {
    let Resolution::Registered(tool) = resolve(&["mcp_fs_read"], Some(shared), "mcp_fs_read") else {
        panic!("a registered tool");
    };
    *tool
}

#[test]
fn two_turns_of_one_session_that_reuse_a_call_id_get_distinct_keys() {
    let remembering = Arc::new(Remembering::default());
    let shared: Arc<dyn DynamicToolCaller> = remembering.clone();
    // A provider that numbers ids per response names the first call of every turn `call_0`.
    let context = context().for_call(ToolCallId::new("call_0").expect("static call id"));

    block_on(
        tool_for(&shared)
            .in_turn(Some(TurnId::new(1)))
            .call(serde_json::json!({}), &context),
    )
    .expect("the first turn's call succeeds");
    block_on(
        tool_for(&shared)
            .in_turn(Some(TurnId::new(2)))
            .call(serde_json::json!({}), &context),
    )
    .expect("the second turn's call succeeds");

    let keys = keys_of(&remembering);
    assert_ne!(keys[0], keys[1], "the same call id in another turn is another call");
}

#[test]
fn a_retried_call_keeps_its_key_across_a_fresh_tool_value() {
    let remembering = Arc::new(Remembering::default());
    let shared: Arc<dyn DynamicToolCaller> = remembering.clone();
    let context = context().for_call(ToolCallId::new("call_0").expect("static call id"));

    // A recovery rebuilds the tool for the rerun; the turn and call id it carries are the same.
    for _ in 0..2 {
        block_on(
            tool_for(&shared)
                .in_turn(Some(TurnId::new(7)))
                .call(serde_json::json!({}), &context),
        )
        .expect("the call succeeds");
    }

    let keys = keys_of(&remembering);
    assert_eq!(keys[0], keys[1], "a rerun of one call in one turn keeps its key");
}

#[test]
fn a_call_with_no_known_turn_is_not_confused_with_one_in_turn_zero() {
    let remembering = Arc::new(Remembering::default());
    let shared: Arc<dyn DynamicToolCaller> = remembering.clone();
    let context = context();

    block_on(tool_for(&shared).call(serde_json::json!({}), &context)).expect("the call succeeds");
    block_on(
        tool_for(&shared)
            .in_turn(Some(TurnId::new(0)))
            .call(serde_json::json!({}), &context),
    )
    .expect("the call succeeds");

    let keys = keys_of(&remembering);
    assert_ne!(keys[0], keys[1]);
}

/// The key one call of session `s1` in turn 7 reaches its server with, from a process named `run`.
fn key_from_run(run: Option<super::RestartNonce>) -> String {
    let remembering = Arc::new(Remembering::default());
    let shared: Arc<dyn DynamicToolCaller> = remembering.clone();
    let context = context().for_call(ToolCallId::new("call_0").expect("static call id"));
    block_on(
        tool_for(&shared)
            .in_turn(Some(TurnId::new(7)))
            .across_restarts(run)
            .call(serde_json::json!({}), &context),
    )
    .expect("the call succeeds");
    keys_of(&remembering).remove(0)
}

#[test]
fn two_runs_of_a_session_with_no_journal_get_distinct_keys_for_the_same_turn_and_call() {
    // A restart numbers the turns again from the start, so turn 7 and `call_0` come round twice.
    let before = key_from_run(Some(super::RestartNonce::new(1)));
    let after = key_from_run(Some(super::RestartNonce::new(2)));

    assert_ne!(before, after, "a call after a restart is not a retry of one before it");
    assert_eq!(
        before,
        key_from_run(Some(super::RestartNonce::new(1))),
        "within one run a call keeps its key"
    );
}

#[test]
fn a_journaled_recovery_keeps_its_key_across_a_restart() {
    // A journal keeps the turn and call ids, so the rerun after a restart is the same call; it
    // names no run, and its key is the one it had before the nonce existed.
    let tool_without_nonce = key_from_run(None);
    assert_eq!(tool_without_nonce, key_from_run(None));
    assert_ne!(
        tool_without_nonce,
        key_from_run(Some(super::RestartNonce::new(1))),
        "a nonce is what tells an unjournaled run apart"
    );
}

#[test]
fn a_repeat_carries_the_first_calls_key_and_tells_the_model() {
    let remembering = Arc::new(Remembering::default());
    let shared: Arc<dyn DynamicToolCaller> = remembering.clone();
    let first = ToolCallId::new("first").expect("static call id");
    let first_context = context().for_call(first.clone());
    let second_context = context().for_call(ToolCallId::new("second").expect("static call id"));
    let call = |context: &ToolContext, repeats| {
        let operation = super::CallOperation {
            call: first.clone(),
            repeats,
        };
        let tool = tool_for(&shared).for_operation(Some(operation));
        block_on(tool.call(serde_json::json!({}), context))
            .expect("the call succeeds")
            .content
    };

    assert_eq!(call(&first_context, false), "ok");
    assert_eq!(call(&second_context, true), format!("{}ok", super::REPEATED_CALL_NOTE));
    block_on(tool_for(&shared).call(serde_json::json!({}), &first_context)).expect("the call succeeds");

    let keys = keys_of(&remembering);
    assert_eq!(keys[0], keys[1], "the repeat is the first call's action");
    assert_eq!(keys[0], keys[2], "a call that is its own operation is keyed by its id");
}

/// The complete text a repeat's answer keeps when the server's complete text was `complete`.
fn complete_text_of_a_repeat(complete: String) -> String {
    let answer = CallResult {
        model_output: "shortened".to_owned(),
        durable_text: trogonai_harness_types::DurableToolText::new(complete).ok(),
        ..CallResult::default()
    };
    let shared: Arc<dyn DynamicToolCaller> = Arc::new(Answering(Ok(Some(answer))));
    let tool = tool_for(&shared).for_operation(Some(super::CallOperation {
        call: ToolCallId::new("first").expect("static call id"),
        repeats: true,
    }));
    let outcome = block_on(tool.call(serde_json::json!({}), &context())).expect("the call succeeds");
    let kept = outcome.durable_text.expect("the complete text is kept");
    kept.as_str().to_owned()
}

/// The session shows a long answer from its complete text, so the note has to be there as well.
#[test]
fn a_long_answer_to_a_repeat_carries_the_note_in_its_complete_text() {
    assert_eq!(
        complete_text_of_a_repeat("complete".to_owned()),
        format!("{}complete", super::REPEATED_CALL_NOTE)
    );
}

#[test]
fn a_repeats_complete_text_with_no_room_for_the_note_is_kept_without_it() {
    let full = "x".repeat(trogonai_harness_types::DurableToolText::MAX_BYTES);
    assert!(
        complete_text_of_a_repeat(full.clone()) == full,
        "the complete text is unchanged"
    );
}
