use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream;
use serde_json::{Value, json};
use trogonai_harness_agent::model_call_hook::{CallMessages, ModelCallHook, ModelCallIndex};
use trogonai_harness_config::{MaxAgentSteps, MaxTurnTokens};
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::{
    FinishReason, Message, ProviderCompletion, ProviderFailureCause, ProviderUsage, ToolCall, ToolCallId, ToolName,
};

use crate::fixture::{Collected, active_session, launch_config, server_host};
use crate::jsonrpc::{ProviderFailure, RequestId, RpcError};
use crate::prompt::handle_prompt::AcpPromptHandler;
use crate::prompt_seam::{PromptHandler, PromptHandles, PromptRequest, TerminalOutcome};
use crate::server::ServerState;
use crate::wire::StopReason;

struct UsageModel {
    generations: Mutex<VecDeque<ProviderCompletion>>,
    requests: Mutex<usize>,
}

impl UsageModel {
    fn new(generations: impl IntoIterator<Item = (Option<ToolCall>, ProviderUsage)>) -> Arc<Self> {
        Self::scripted(generations.into_iter().map(|(tool_call, usage)| ProviderCompletion {
            finish_reason: Some(if tool_call.is_some() {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }),
            content: tool_call.is_none().then(|| "done".to_owned()),
            tool_calls: tool_call.into_iter().collect(),
            usage,
            ..ProviderCompletion::default()
        }))
    }

    fn scripted(generations: impl IntoIterator<Item = ProviderCompletion>) -> Arc<Self> {
        Arc::new(Self {
            generations: Mutex::new(generations.into_iter().collect()),
            requests: Mutex::new(0),
        })
    }

    fn request_count(&self) -> usize {
        *self.requests.lock().expect("model request count not poisoned")
    }
}

#[async_trait]
impl StreamProvider for UsageModel {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        *self.requests.lock().expect("model request count not poisoned") += 1;
        let completion = self
            .generations
            .lock()
            .expect("model generations not poisoned")
            .pop_front()
            .expect("the prompt must not request more generations than scripted");
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }

    async fn models(&self) -> Result<Vec<trogonai_harness_types::ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

fn search_call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("valid tool call id"),
        ToolName::new("capability_search").expect("valid tool name"),
        json!({"query":"file search"}).to_string(),
    )
}

fn prompt_request(handles: &PromptHandles<OfflineTransport>) -> PromptRequest {
    prompt_request_with_text(handles, "Search twice and summarize.")
}

fn prompt_request_with_text(handles: &PromptHandles<OfflineTransport>, prompt_text: &str) -> PromptRequest {
    crate::prompt::test_support::read_input(
        handles,
        PromptRequest {
            input: Default::default(),
            id: Some(RequestId::Integer(7)),
            params: Some(json!({
                "sessionId": handles.session.session_id.as_str(),
                "prompt": [{"type":"text", "text":prompt_text}]
            })),
            mode: handles.session.settings().mode.clone(),
            permission_mode: trogonai_harness_contracts::PermissionMode::Auto,
        },
    )
}

fn setup(
    provider: Arc<UsageModel>,
) -> (
    Collected,
    PromptHandles<OfflineTransport>,
    Arc<trogonai_harness_host::private_state::memory::MemoryPrivateDir>,
) {
    let sink = Collected::default();
    let config = launch_config()
        .with_stream_provider(provider)
        .with_allow_native_tools(true);
    let mut host = server_host();
    host.entropy = Arc::new(trogonai_harness_host::memory::SequentialEntropy::new());
    let mut state = ServerState::new(config, Box::new(sink.clone()), host);
    let mut session = active_session();
    let private_dir = trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
        trogonai_harness_host::Mode::PRIVATE_DIR,
    );
    let root = trogonai_harness_session::root::SessionsRoot::over(
        trogonai_harness_host::private_state::PrivateStore::new(private_dir.clone()),
        "/profile/sessions",
        trogonai_harness_session::log_markers::OpenMode::Writable,
    );
    let mut writable = futures_executor::block_on(
        root.start_conversation_session(
            trogonai_harness_session::DurableSessionState::new(
                session.session_id.clone(),
                trogonai_harness_session::WorkspaceRoot::new(
                    session.settings().workspace_root.as_path().to_str().unwrap(),
                )
                .unwrap(),
                trogonai_harness_types::UnixMillis::new(0),
                trogonai_harness_session::DurableSessionPreferences {
                    provider: None,
                    service_tier: trogonai_harness_types::service_tier::ServiceTierPreference::Off,
                    model: session.settings().model.clone(),
                    effort: trogonai_harness_types::ReasoningEffort::Auto,
                    fast_mode: false,
                },
            ),
            &state.host.log_options,
            &state.host.session_host(),
        ),
    )
    .expect("writable session log");
    futures_executor::block_on(
        trogonai_harness_session::start::attach_loaded_writable_child_capability(root.display_root(), &mut writable),
    )
    .expect("a tool result store");
    session.log = crate::active_session::SessionLog::writable(
        trogonai_harness_session::NativeWritableSession::from_conversation(writable),
    );
    state.connection.borrow_mut().workspace_root = Some(session.settings().workspace_root.clone());
    state.active_session = Some(session);
    (
        sink,
        state.prompt_handles().expect("active session handles"),
        private_dir,
    )
}

fn usage_response(outcome: TerminalOutcome) -> Value {
    let TerminalOutcome::StopReasonWithUsage(StopReason::EndTurn, usage) = outcome else {
        panic!("expected completed prompt with usage, got {outcome:?}");
    };
    crate::wire::prompt_response(crate::wire::ProtocolVersion::V1, StopReason::EndTurn, Some(usage))
        .expect("version 1 answers a prompt when its turn ends")
}

struct StopBeforeDispatch;

#[async_trait(?Send)]
impl ModelCallHook for StopBeforeDispatch {
    async fn before_call(&self, _call: ModelCallIndex, _assembled: &[Message]) -> CallMessages {
        CallMessages::Abort
    }
}

#[test]
fn host_abort_returns_the_step_limit_without_provider_usage() {
    let provider = UsageModel::new([]);
    let (_sink, handles, _private_dir) = setup(provider.clone());
    handles.session.settings_mut().agent_step_limit = MaxAgentSteps::from_count(3);
    *handles.session.model_call_hook.borrow_mut() = Some(Arc::new(StopBeforeDispatch));

    let outcome = futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), prompt_request(&handles)))
        .expect("prompt handler completes");

    assert_eq!(provider.request_count(), 0);
    let TerminalOutcome::StopReason(reason) = outcome else {
        panic!("expected a stop without provider usage, got {outcome:?}");
    };
    assert_eq!(
        crate::wire::prompt_response(crate::wire::ProtocolVersion::V1, reason, None),
        Some(json!({"stopReason":"max_turn_requests"}))
    );
}

#[test]
fn prompt_ending_distinguishes_step_and_token_limits_without_another_request() {
    let usage = reported(Some(10), Some(4));
    for (steps, tokens, reason) in [(1, 0, StopReason::MaxModelTurns), (0, 14, StopReason::MaxOutputTokens)] {
        let provider = UsageModel::new([(Some(search_call("search-one")), usage)]);
        let (_sink, handles, _private_dir) = setup(provider.clone());
        handles.session.settings_mut().agent_step_limit = MaxAgentSteps::from_count(steps);
        handles.session.settings_mut().turn_tokens = MaxTurnTokens::from_count(tokens);

        let outcome =
            futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), prompt_request(&handles)))
                .expect("prompt handler completes");

        assert_eq!(outcome, TerminalOutcome::StopReasonWithUsage(reason, usage));
        assert_eq!(provider.request_count(), 1);
    }
}

#[test]
fn prompt_ending_preserves_a_refusal_and_a_typed_provider_failure_without_retrying() {
    let usage = reported(Some(10), Some(4));
    for (reason, expected) in [
        (
            FinishReason::ContentFilter,
            TerminalOutcome::StopReasonWithUsage(StopReason::Refused, usage),
        ),
        (
            FinishReason::ProviderError,
            TerminalOutcome::RpcError(RpcError::provider_failure(ProviderFailure::ProviderError)),
        ),
    ] {
        let provider = UsageModel::scripted([ProviderCompletion {
            finish_reason: Some(reason),
            provider_failure_cause: Some(ProviderFailureCause::NonRetryable),
            usage,
            ..ProviderCompletion::default()
        }]);
        let (_sink, handles, _private_dir) = setup(provider.clone());

        let outcome =
            futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), prompt_request(&handles)))
                .expect("prompt handler completes");

        assert_eq!(outcome, expected, "{reason:?}");
        assert_eq!(provider.request_count(), 1);
    }
}

#[test]
fn exported_prompt_sums_each_generation_once_across_a_multi_step_tool_loop() {
    let provider = UsageModel::new([
        (
            Some(search_call("search-one")),
            ProviderUsage {
                input_tokens: Some(10),
                output_tokens: Some(4),
                reasoning_tokens: Some(2),
                ..ProviderUsage::default()
            },
        ),
        (
            Some(search_call("search-two")),
            ProviderUsage {
                input_tokens: Some(12),
                output_tokens: Some(5),
                reasoning_tokens: Some(3),
                ..ProviderUsage::default()
            },
        ),
        (
            None,
            ProviderUsage {
                input_tokens: Some(14),
                output_tokens: Some(6),
                reasoning_tokens: Some(4),
                ..ProviderUsage::default()
            },
        ),
        (
            None,
            ProviderUsage {
                input_tokens: Some(7),
                output_tokens: Some(2),
                reasoning_tokens: None,
                ..ProviderUsage::default()
            },
        ),
    ]);
    let (_sink, handles, _private_dir) = setup(provider.clone());

    let outcome = futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), prompt_request(&handles)))
        .expect("prompt handler completes");

    assert_eq!(3, provider.request_count(), "two tool rounds and final answer");
    let response = usage_response(outcome);
    assert_eq!(36, response["_meta"]["trogonai"]["usage"]["inputTokens"]);
    assert_eq!(15, response["_meta"]["trogonai"]["usage"]["outputTokens"]);
    assert_eq!(9, response["_meta"]["trogonai"]["usage"]["reasoningTokens"]);

    let next_outcome =
        futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), prompt_request(&handles)))
            .expect("next prompt completes");
    assert_eq!(4, provider.request_count());
    let next_response = usage_response(next_outcome);
    assert_eq!(7, next_response["_meta"]["trogonai"]["usage"]["inputTokens"]);
    assert_eq!(2, next_response["_meta"]["trogonai"]["usage"]["outputTokens"]);
    assert!(
        next_response["_meta"]["trogonai"]["usage"]
            .get("reasoningTokens")
            .is_none()
    );
}

#[test]
fn exported_prompt_keeps_reasoning_unknown_when_a_generation_omits_it() {
    let provider = UsageModel::new([
        (
            Some(search_call("search-one")),
            ProviderUsage {
                input_tokens: Some(10),
                output_tokens: Some(4),
                reasoning_tokens: Some(2),
                ..ProviderUsage::default()
            },
        ),
        (
            None,
            ProviderUsage {
                input_tokens: Some(12),
                output_tokens: Some(5),
                reasoning_tokens: None,
                ..ProviderUsage::default()
            },
        ),
    ]);
    let (_sink, handles, _private_dir) = setup(provider.clone());

    let outcome = futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), prompt_request(&handles)))
        .expect("prompt handler completes");

    assert_eq!(2, provider.request_count(), "tool round and final answer");
    let response = usage_response(outcome);
    assert_eq!(22, response["_meta"]["trogonai"]["usage"]["inputTokens"]);
    assert_eq!(9, response["_meta"]["trogonai"]["usage"]["outputTokens"]);
    assert!(response["_meta"]["trogonai"]["usage"].get("reasoningTokens").is_none());
}

const CONTEXT_WINDOW: u32 = 128_000;

fn windowed(model: &str) -> trogonai_harness_gateway::Capabilities {
    trogonai_harness_gateway::Capabilities::for_model(model)
        .with_context_window(std::num::NonZeroU32::new(CONTEXT_WINDOW))
}

fn setup_with_context_window(provider: Arc<UsageModel>) -> (Collected, PromptHandles<OfflineTransport>) {
    let (sink, handles, _private_dir) = setup(provider);
    handles.connection.borrow_mut().capability_resolver =
        trogonai_harness_gateway::CatalogCapabilities::new().with_fallback(windowed);
    (sink, handles)
}

fn reported(input: Option<u64>, output: Option<u64>) -> ProviderUsage {
    ProviderUsage {
        input_tokens: input,
        output_tokens: output,
        ..ProviderUsage::default()
    }
}

fn run_prompt(handles: &PromptHandles<OfflineTransport>) {
    futures_executor::block_on(AcpPromptHandler.handle_prompt(handles.clone(), prompt_request(handles)))
        .expect("prompt handler completes");
}

fn usage_updates(sink: &Collected) -> Vec<Value> {
    sink.frames()
        .iter()
        .filter_map(|frame| serde_json::from_str::<Value>(frame).ok())
        .filter(|frame| frame["method"] == "session/update")
        .map(|frame| frame["params"]["update"].clone())
        .filter(|update| update["sessionUpdate"] == "usage_update")
        .collect()
}

#[test]
fn a_second_turn_with_fewer_completions_reports_its_own_last_completion() {
    let provider = UsageModel::new([
        (Some(search_call("search-one")), reported(Some(10), Some(4))),
        (Some(search_call("search-two")), reported(Some(12), Some(5))),
        (None, reported(Some(14), Some(6))),
        (None, reported(Some(7), Some(2))),
    ]);
    let (sink, handles) = setup_with_context_window(provider);

    run_prompt(&handles);
    run_prompt(&handles);

    assert_eq!(
        usage_updates(&sink),
        [
            json!({"sessionUpdate":"usage_update","used":20,"size":CONTEXT_WINDOW}),
            json!({"sessionUpdate":"usage_update","used":9,"size":CONTEXT_WINDOW}),
        ]
    );
}

#[test]
fn a_partial_report_keeps_the_previous_context_used() {
    let provider = UsageModel::new([
        (Some(search_call("search-one")), reported(Some(10), Some(4))),
        (None, reported(Some(12), None)),
    ]);
    let (sink, handles) = setup_with_context_window(provider);

    run_prompt(&handles);

    assert_eq!(
        usage_updates(&sink),
        [json!({"sessionUpdate":"usage_update","used":14,"size":CONTEXT_WINDOW})]
    );
}

#[test]
fn no_usage_update_is_sent_before_any_report() {
    let provider = UsageModel::new([
        (None, ProviderUsage::default()),
        (None, reported(Some(3), Some(1))),
        (None, ProviderUsage::default()),
    ]);
    let (sink, handles) = setup_with_context_window(provider);

    run_prompt(&handles);
    assert!(usage_updates(&sink).is_empty());

    run_prompt(&handles);
    run_prompt(&handles);
    assert_eq!(
        usage_updates(&sink),
        [json!({"sessionUpdate":"usage_update","used":4,"size":CONTEXT_WINDOW})],
        "a turn whose completions report nothing sends nothing"
    );
}

#[test]
fn a_failed_durable_history_append_blocks_the_next_prompt_before_generation() {
    let provider = UsageModel::new([
        (
            None,
            ProviderUsage {
                input_tokens: Some(8),
                output_tokens: Some(3),
                ..ProviderUsage::default()
            },
        ),
        (
            None,
            ProviderUsage {
                input_tokens: Some(5),
                output_tokens: Some(2),
                ..ProviderUsage::default()
            },
        ),
    ]);
    let (_sink, handles, private_dir) = setup(provider.clone());
    private_dir.faults().fail_writes_on_payload(b"\"turn_completed\":");

    let failed_outcome = futures_executor::block_on(
        AcpPromptHandler.handle_prompt(handles.clone(), prompt_request_with_text(&handles, "unsaved prompt")),
    )
    .expect("handler returns the durable-save failure as an ACP error");
    assert!(matches!(failed_outcome, TerminalOutcome::RpcError(_)));
    assert_eq!(1, provider.request_count());
    assert!(
        private_dir.faults().refused_writes() > 0,
        "the actual terminal history write must reach the targeted storage refusal"
    );
    let blocked = futures_executor::block_on(
        AcpPromptHandler.handle_prompt(handles.clone(), prompt_request_with_text(&handles, "blocked follow-up")),
    )
    .expect("handler returns an ACP outcome");
    assert!(matches!(blocked, TerminalOutcome::RpcError(_)));
    assert_eq!(
        1,
        provider.request_count(),
        "the follow-up must be refused before sending unsaved history to the model"
    );
}
