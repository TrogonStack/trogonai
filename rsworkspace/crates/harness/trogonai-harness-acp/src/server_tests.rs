use async_trait::async_trait;
use futures_executor::block_on;
use futures_util::stream;
use trogonai_harness_agent::prompt_queue::{SteeringBoundaryKind, SteeringBoundaryResult};
use trogonai_harness_agent::steering_guidance::SteeringBoundarySource;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, StreamProvider};
use trogonai_harness_host::memory::OfflineTransport;
use trogonai_harness_types::{ProviderUsage, TurnId};

use super::*;
use crate::checkpoint_context::CheckpointContext;
use crate::fixture::Collected;
use crate::jsonrpc::{RpcError, error_code};
use crate::prompt_seam::{NoPromptHandler, PromptError};
use crate::wire::StopReason;
use futures_util::Stream;
use sha2::Digest;
use std::pin::Pin;
use std::task::{Context, Poll};
use trogonai_harness_gateway::CredentialSeam;
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::service_tier::ServiceTierPreference;

/// Sleeps until the test wakes it, so silence is a clock movement rather than a wait.
struct WakeTimer(CancelToken);

#[async_trait]
impl trogonai_harness_host::Timer for WakeTimer {
    async fn sleep(&self, _: std::time::Duration) {
        self.0.cancelled().await;
    }
}

#[derive(Clone)]
struct SharedScript(std::sync::Arc<trogonai_harness_host::memory::ScriptedTransport>);

#[async_trait]
impl trogonai_harness_host::HttpTransport for SharedScript {
    async fn send(
        &self,
        request: trogonai_harness_host::HttpRequest,
    ) -> Result<trogonai_harness_host::HttpResponse, trogonai_harness_host::HttpError> {
        trogonai_harness_host::HttpTransport::send(self.0.as_ref(), request).await
    }
}

#[test]
fn the_default_gateway_route_ends_a_silent_stream_after_ten_minutes() {
    let clock = FixedClock::new();
    let wake = CancelToken::new();
    let mut host = crate::fixture::server_host();
    host.clock = Arc::new(clock.clone());
    host.timer = Arc::new(WakeTimer(wake.clone()));
    let cfg = crate::fixture::launch_config_over(SharedScript(Arc::new(
        ScriptedTransport::new().answering(ScriptedReply::new(200).pending_body()),
    )));
    let connection = Connection::new(&host);
    let provider = stream_provider_for(&cfg, ProviderId::Gateway, &connection, &host, CancelToken::new(), None);
    let mut events = block_on(provider.stream(trogonai_harness_contracts::provider::ProviderRequest {
        model: trogonai_harness_types::ModelId::new("model").expect("model"),
        messages: vec![trogonai_harness_types::Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: trogonai_harness_contracts::provider::ToolChoice::Auto,
        options: trogonai_harness_contracts::provider::RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }))
    .expect("the head is accepted");
    let mut context = Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(Pin::new(&mut events).poll_next(&mut context).is_pending());
    clock.advance(trogonai_harness_gateway::AGENT_STREAM_STALL_TIMEOUT);
    wake.cancel();
    let polled = Pin::new(&mut events).poll_next(&mut context);
    let Poll::Ready(Some(Err(error))) = polled else {
        panic!("a silent gateway stream must end once ten minutes pass, got {polled:?}");
    };
    assert!(
        matches!(
            error,
            ProviderError::Transport {
                failure: trogonai_harness_contracts::provider::NetworkFailure {
                    cause: trogonai_harness_contracts::provider::NetworkFailureCause::StreamStalled,
                    delivery: trogonai_harness_contracts::provider::Delivery::PossiblySent,
                },
                ..
            }
        ),
        "the ACP gateway route reports a stall, got {error:?}"
    );
}

#[derive(Debug)]
struct CancelledPromptHandler;

struct AwaitProviderPromptHandler(CancelToken);

#[async_trait(?Send)]
impl PromptHandler<OfflineTransport> for AwaitProviderPromptHandler {
    async fn handle_prompt(
        &self,
        _handles: PromptHandles<OfflineTransport>,
        _request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        self.0.cancelled().await;
        Ok(TerminalOutcome::StopReason(StopReason::EndTurn))
    }
}

struct WithheldClientInput {
    prompt: Option<Vec<u8>>,
    eof: CancelToken,
}

struct PromptWake(std::sync::atomic::AtomicUsize);

impl std::task::Wake for PromptWake {
    fn wake(self: Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
    fn wake_by_ref(self: &Arc<Self>) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[async_trait(?Send)]
impl AsyncByteSource for WithheldClientInput {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        if let Some(prompt) = self.prompt.take() {
            assert!(prompt.len() <= destination.len());
            destination[..prompt.len()].copy_from_slice(&prompt);
            return prompt.len();
        }
        self.eof.cancelled().await;
        0
    }
}

#[test]
fn the_async_server_answers_a_completed_prompt_while_client_input_is_withheld() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    let completed = CancelToken::new();
    let eof = CancelToken::new();
    let source = WithheldClientInput {
        prompt: Some(
            b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"session/prompt\",\"params\":{\"prompt\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n".to_vec(),
        ),
        eof: eof.clone(),
    };
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(AwaitProviderPromptHandler(completed.clone()));
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let mut serving = Box::pin(state.serve_async(Reader::new(source), backend, handler));
    let wakes = Arc::new(PromptWake(std::sync::atomic::AtomicUsize::new(0)));
    let waker = std::task::Waker::from(Arc::clone(&wakes));
    let mut context = Context::from_waker(&waker);
    assert!(serving.as_mut().poll(&mut context).is_pending());
    assert!(!sink.frames().iter().any(|frame| frame.contains("\"id\":42")));
    completed.cancel();
    assert!(
        wakes.0.load(Ordering::SeqCst) > 0,
        "the provider completion must wake the actual server task"
    );
    assert!(serving.as_mut().poll(&mut context).is_pending());
    assert!(
        sink.frames().iter().any(|frame| {
            let response: serde_json::Value = serde_json::from_str(frame).unwrap();
            response["id"] == 42 && response["result"]["stopReason"] == "end_turn"
        }),
        "a completed provider must answer without another client frame or EOF"
    );
    eof.cancel();
    assert_eq!(serving.as_mut().poll(&mut context), Poll::Ready(()));
}

struct FragmentedClientInput {
    frames: std::collections::VecDeque<(CancelToken, Vec<u8>)>,
    eof: CancelToken,
}

#[async_trait(?Send)]
impl AsyncByteSource for FragmentedClientInput {
    async fn read(&mut self, destination: &mut [u8]) -> usize {
        if let Some((ready, _)) = self.frames.front() {
            ready.cancelled().await;
            let (_, bytes) = self.frames.pop_front().unwrap();
            assert!(bytes.len() <= destination.len());
            destination[..bytes.len()].copy_from_slice(&bytes);
            return bytes.len();
        }
        self.eof.cancelled().await;
        0
    }
}

fn ready_input() -> CancelToken {
    let ready = CancelToken::new();
    ready.cancel();
    ready
}

#[test]
fn prompt_completion_preserves_an_incomplete_client_frame() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    let completed = CancelToken::new();
    let suffix = CancelToken::new();
    let eof = CancelToken::new();
    let source = FragmentedClientInput {
            frames: [
                (ready_input(), b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"session/prompt\",\"params\":{\"prompt\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n{\"jsonrpc\":\"2.0\",\"id\":43,".to_vec()),
                (suffix.clone(), format!("\"method\":\"session/set_mode\",\"params\":{{\"sessionId\":\"{}\",\"modeId\":\"review\"}}}}\n", state.active_session.as_ref().unwrap().session_id.as_str()).into_bytes()),
            ].into(),
            eof: eof.clone(),
        };
    let mut serving = Box::pin(state.serve_async(
        Reader::new(source),
        Rc::new(OkCommitBackend),
        Rc::new(AwaitProviderPromptHandler(completed.clone())),
    ));
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(serving.as_mut().poll(&mut context).is_pending());
    completed.cancel();
    assert!(serving.as_mut().poll(&mut context).is_pending());
    suffix.cancel();
    assert!(serving.as_mut().poll(&mut context).is_pending());
    assert!(
        sink.frames().iter().any(|frame| {
            let response: serde_json::Value = serde_json::from_str(frame).unwrap();
            response["id"] == 43 && response.get("result").is_some()
        }),
        "prompt completion cannot discard bytes already read from the client"
    );
    eof.cancel();
    assert!(serving.as_mut().poll(&mut context).is_ready());
}

#[test]
fn a_ready_prompt_is_not_starved_by_buffered_client_frames_or_eof() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    let source = WithheldClientInput {
            prompt: Some(b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"session/prompt\",\"params\":{\"prompt\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n{\"jsonrpc\":\"2.0\",\"id\":43,\"result\":null}\n".to_vec()),
            eof: ready_input(),
        };
    block_on(state.serve_async(
        Reader::new(source),
        Rc::new(OkCommitBackend),
        Rc::new(CancelledPromptHandler),
    ));
    let frames: Vec<serde_json::Value> = sink
        .frames()
        .iter()
        .map(|frame| serde_json::from_str(frame).unwrap())
        .collect();
    assert!(
        frames.iter().any(|frame| frame["id"] == 42),
        "buffered input must not starve a ready prompt or lose its outcome at EOF"
    );
}

struct WaitForClientCancellation;

#[async_trait(?Send)]
impl PromptHandler<OfflineTransport> for WaitForClientCancellation {
    async fn handle_prompt(
        &self,
        handles: PromptHandles<OfflineTransport>,
        _request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        handles.session.cancel_token.cancelled().await;
        Ok(TerminalOutcome::StopReason(StopReason::Cancelled))
    }
}

#[test]
fn async_client_cancellation_remains_responsive_and_eof_finishes_the_server() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    let cancel_frame = CancelToken::new();
    let eof = CancelToken::new();
    let source = FragmentedClientInput {
        frames: [
            (
                ready_input(),
                b"{\"jsonrpc\":\"2.0\",\"id\":42,\"method\":\"session/prompt\",\"params\":{\"prompt\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n".to_vec(),
            ),
            (
                cancel_frame.clone(),
                b"{\"jsonrpc\":\"2.0\",\"method\":\"session/cancel\",\"params\":{}}\n".to_vec(),
            ),
        ]
        .into(),
        eof: eof.clone(),
    };
    let mut serving = Box::pin(state.serve_async(
        Reader::new(source),
        Rc::new(OkCommitBackend),
        Rc::new(WaitForClientCancellation),
    ));
    let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
    assert!(serving.as_mut().poll(&mut context).is_pending());
    cancel_frame.cancel();
    assert!(serving.as_mut().poll(&mut context).is_pending());
    assert!(sink.frames().iter().any(|frame| {
        let response: serde_json::Value = serde_json::from_str(frame).unwrap();
        response["id"] == 42 && response["result"]["stopReason"] == "cancelled"
    }));
    eof.cancel();
    assert!(serving.as_mut().poll(&mut context).is_ready());
}

#[async_trait(?Send)]
impl PromptHandler<OfflineTransport> for CancelledPromptHandler {
    async fn handle_prompt(
        &self,
        _handles: PromptHandles<OfflineTransport>,
        _request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        Ok(TerminalOutcome::StopReason(StopReason::Cancelled))
    }
}

struct HostManagedProvider;

#[async_trait]
impl StreamProvider for HostManagedProvider {
    async fn stream(
        &self,
        _request: trogonai_harness_contracts::provider::ProviderRequest,
    ) -> Result<EventStream, ProviderError> {
        Ok(Box::pin(stream::iter([Ok(
            trogonai_harness_contracts::provider::StreamEvent::Finished(Box::new(
                trogonai_harness_types::ProviderCompletion {
                    finish_reason: Some(trogonai_harness_types::FinishReason::Stop),
                    ..trogonai_harness_types::ProviderCompletion::default()
                },
            )),
        )])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[test]
fn apply_session_mode_switches_mode_and_permission_mode_together() {
    let registry = crate::fixture::test_modes();
    let session = crate::fixture::active_session();

    apply_session_mode(&registry, &session, "review").expect("a registered mode");

    assert_eq!(session.settings().mode.as_str(), "review");
    assert_eq!(
        session.settings().permission_mode,
        trogonai_harness_contracts::permission::PermissionMode::Ask
    );
}

#[test]
fn apply_session_mode_leaves_the_session_untouched_on_an_unknown_id() {
    let registry = crate::fixture::test_modes();
    let session = crate::fixture::active_session();
    session.settings_mut().permission_mode = trogonai_harness_contracts::permission::PermissionMode::Auto;

    assert!(matches!(
        apply_session_mode(&registry, &session, "does-not-exist"),
        Err(SessionModeError::UnknownMode(_))
    ));

    assert_eq!(session.settings().mode.as_str(), "inspect");
    assert_eq!(
        session.settings().permission_mode,
        trogonai_harness_contracts::permission::PermissionMode::Auto
    );
}

#[test]
fn apply_session_mode_leaves_the_session_untouched_on_an_invalid_mode_id() {
    let registry = crate::fixture::test_modes();
    let session = crate::fixture::active_session();

    assert_eq!(
        apply_session_mode(&registry, &session, ""),
        Err(SessionModeError::InvalidId)
    );

    assert_eq!(session.settings().mode.as_str(), "inspect");
}

#[test]
fn session_target_decision_names_how_the_id_relates() {
    assert_eq!(
        decide_session_target(None, Some(&serde_json::json!("sess"))),
        SessionTargetDecision::Inactive
    );
    assert_eq!(
        decide_session_target(Some("sess"), None),
        SessionTargetDecision::Missing
    );
    assert_eq!(
        decide_session_target(Some("sess"), Some(&serde_json::json!(""))),
        SessionTargetDecision::Missing
    );
    assert_eq!(
        decide_session_target(Some("sess"), Some(&serde_json::json!("sess"))),
        SessionTargetDecision::Exact
    );
    assert_eq!(
        decide_session_target(Some("sess"), Some(&serde_json::json!("other"))),
        SessionTargetDecision::Mismatch
    );
}

#[test]
fn request_ids_compare_by_kind_and_value() {
    assert!(request_ids_equal(&RequestId::Integer(7), &RequestId::Integer(7)));
    assert!(!request_ids_equal(
        &RequestId::Integer(7),
        &RequestId::Text("7".to_owned())
    ));
    assert!(request_ids_equal(&RequestId::Null, &RequestId::Null));
    assert_eq!(
        request_id_from_value(&serde_json::json!(3)),
        Some(RequestId::Integer(3))
    );
    assert_eq!(
        request_id_from_value(&serde_json::json!("a")),
        Some(RequestId::Text("a".to_owned()))
    );
}

#[test]
fn a_refreshable_credential_past_its_deadline_is_not_ready() {
    assert!(!credential_ready_at(
        Some(CredentialSource::TrogonaiLogin),
        "token",
        Some(10),
        20
    ));
    assert!(credential_ready_at(
        Some(CredentialSource::TrogonaiLogin),
        "token",
        Some(30),
        20
    ));
    assert!(credential_matches_provider(
        Some(CredentialSource::ChatgptSubscription),
        trogonai_harness_types::ProviderId::Codex
    ));
    assert!(!credential_matches_provider(
        Some(CredentialSource::AiGatewayApiKey),
        trogonai_harness_types::ProviderId::Codex
    ));
}

#[test]
fn a_request_with_an_id_wants_a_reply() {
    let msg = Message {
        id: Some(crate::jsonrpc::RequestId::Integer(1)),
        method: "session/new".to_string(),
        ..Message::default()
    };
    assert!(should_respond_to_message(&msg));
}

#[test]
fn a_notification_wants_no_reply_even_with_an_id() {
    let msg = Message {
        id: None,
        method: "session/cancel".to_string(),
        ..Message::default()
    };
    assert!(!should_respond_to_message(&msg));
}

#[test]
fn a_reply_to_something_trogonai_sent_wants_no_reply_of_its_own() {
    let msg = Message {
        id: Some(crate::jsonrpc::RequestId::Integer(1)),
        method: String::new(),
        result: Some(serde_json::json!(null)),
        ..Message::default()
    };
    assert!(!should_respond_to_message(&msg));
}

#[test]
fn a_new_connection_is_not_initialized_and_holds_no_session() {
    let state = crate::fixture::server_state();

    assert!(!state.initialized());
    assert!(state.active_session.is_none());
    assert!(state.active_prompt.is_none());
}

#[test]
fn cancelling_interrupts_the_session_and_releases_outbound_waiters() {
    let mut state = crate::fixture::server_state();
    state.active_session = Some(crate::fixture::active_session());
    let pending = state
        .outbound
        .begin(crate::outbound::OutboundKind::Permission)
        .expect("room for one request");

    state.handle_cancel();

    let session = state.active_session.as_ref().expect("session kept");
    assert!(session.cancel_flag.load(Ordering::SeqCst));
    let answer = block_on(
        state
            .outbound
            .await_response(pending, crate::outbound::OutboundKind::Permission),
    );
    assert!(answer.is_some_and(|response| response.cancelled));
}

#[test]
fn reaping_runs_the_turn_to_its_end_and_answers_it() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_prompt = Some(ActivePrompt {
        id: Some(RequestId::Integer(4)),
        future: Box::pin(async { TerminalOutcome::StopReason(StopReason::EndTurn) }),
        lifecycle: crate::prompt_lifecycle::PromptLifecycle::default(),
        operation: None,
    });

    block_on(state.cancel_and_reap_active_prompt()).expect("answer delivered");

    assert!(state.active_prompt.is_none());
    assert_eq!(
        sink.frames(),
        vec!["{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":{\"stopReason\":\"end_turn\"}}\n"]
    );
}

#[test]
fn a_turn_that_failed_answers_with_its_error() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let error = RpcError::new(error_code::INTERNAL_ERROR, "PromptFailed");

    state
        .publish_prompt_outcome(
            Some(&RequestId::Integer(5)),
            &TerminalOutcome::RpcError(error),
            &crate::prompt_lifecycle::PromptLifecycle::default(),
        )
        .expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec!["{\"jsonrpc\":\"2.0\",\"id\":5,\"error\":{\"code\":-32603,\"message\":\"PromptFailed\"}}\n"]
    );
}

#[test]
fn a_prompt_outcome_publishes_reasoning_usage() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let outcome = TerminalOutcome::StopReasonWithUsage(
        StopReason::EndTurn,
        trogonai_harness_types::ProviderUsage {
            input_tokens: Some(10),
            output_tokens: Some(25),
            reasoning_tokens: Some(5),
            ..trogonai_harness_types::ProviderUsage::default()
        },
    );

    state
        .publish_prompt_outcome(
            Some(&RequestId::Integer(6)),
            &outcome,
            &crate::prompt_lifecycle::PromptLifecycle::default(),
        )
        .expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![
            "{\"jsonrpc\":\"2.0\",\"id\":6,\"result\":{\"stopReason\":\"end_turn\",\"usage\":{\"totalTokens\":35,\"inputTokens\":10,\"outputTokens\":25,\"thoughtTokens\":5},\"_meta\":{\"trogonai\":{\"usage\":{\"inputTokens\":10,\"outputTokens\":25,\"reasoningTokens\":5}}}}}\n"
        ]
    );
}

#[test]
fn releasing_a_session_with_no_log_has_nothing_to_flush() {
    let mut state = crate::fixture::server_state();
    state.active_session = Some(crate::fixture::active_session());

    block_on(state.release_active_session());

    assert!(state.active_session.is_none());
}

#[test]
fn releasing_with_no_session_is_not_a_failure() {
    let mut state = crate::fixture::server_state();

    block_on(state.release_active_session());
    block_on(state.close_active_session());
}

#[test]
fn reaping_if_ready_does_nothing_with_no_active_prompt() {
    let mut state = crate::fixture::server_state();

    state.reap_active_prompt_if_ready().expect("nothing to publish");

    assert!(state.active_prompt.is_none());
}

#[test]
fn reaping_if_ready_publishes_a_turn_that_has_already_finished() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_prompt = Some(ActivePrompt {
        id: Some(RequestId::Integer(7)),
        future: Box::pin(async { TerminalOutcome::StopReason(StopReason::EndTurn) }),
        lifecycle: crate::prompt_lifecycle::PromptLifecycle::default(),
        operation: None,
    });

    state.reap_active_prompt_if_ready().expect("answer delivered");

    assert!(state.active_prompt.is_none());
    assert_eq!(
        sink.frames(),
        vec!["{\"jsonrpc\":\"2.0\",\"id\":7,\"result\":{\"stopReason\":\"end_turn\"}}\n"]
    );
}

#[test]
fn reaping_if_ready_leaves_a_turn_still_running_in_place() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_prompt = Some(ActivePrompt {
        id: Some(RequestId::Integer(8)),
        future: Box::pin(std::future::pending::<TerminalOutcome>()),
        lifecycle: crate::prompt_lifecycle::PromptLifecycle::default(),
        operation: None,
    });

    state.reap_active_prompt_if_ready().expect("nothing to publish yet");

    assert!(state.active_prompt.is_some());
    assert!(sink.frames().is_empty());
}

#[test]
fn dispatch_notification_reaps_a_finished_prompt_even_before_initialization() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_prompt = Some(ActivePrompt {
        id: Some(RequestId::Integer(9)),
        future: Box::pin(async { TerminalOutcome::StopReason(StopReason::EndTurn) }),
        lifecycle: crate::prompt_lifecycle::PromptLifecycle::default(),
        operation: None,
    });
    let msg = Message {
        method: "session/cancel".to_string(),
        ..Message::default()
    };

    dispatch_notification(&mut state, &msg);

    assert!(state.active_prompt.is_none());
    assert_eq!(
        sink.frames(),
        vec!["{\"jsonrpc\":\"2.0\",\"id\":9,\"result\":{\"stopReason\":\"end_turn\"}}\n"]
    );
}

#[test]
fn dispatch_notification_ignores_everything_before_initialization() {
    let mut state = crate::fixture::server_state();
    state.active_session = Some(crate::fixture::active_session());
    let msg = Message {
        method: "session/cancel".to_string(),
        ..Message::default()
    };

    dispatch_notification(&mut state, &msg);

    let session = state.active_session.as_ref().expect("session kept");
    assert!(!session.cancel_flag.load(Ordering::SeqCst));
}

#[test]
fn dispatch_notification_cancels_the_session_once_initialized() {
    let mut state = crate::fixture::server_state();
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    let msg = Message {
        method: "session/cancel".to_string(),
        ..Message::default()
    };

    dispatch_notification(&mut state, &msg);

    let session = state.active_session.as_ref().expect("session kept");
    assert!(session.cancel_flag.load(Ordering::SeqCst));
}

#[test]
fn dispatch_notification_ignores_methods_it_does_not_recognise() {
    let mut state = crate::fixture::server_state();
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    let msg = Message {
        method: "unknown/thing".to_string(),
        ..Message::default()
    };

    dispatch_notification(&mut state, &msg);

    let session = state.active_session.as_ref().expect("session kept");
    assert!(!session.cancel_flag.load(Ordering::SeqCst));
}

#[test]
fn libtrogonai_params_must_be_a_json_object_with_a_session_id() {
    let object = serde_json::json!({"sessionId": "sess-1"});
    let params = parse_libtrogonai_params(Some(&object)).expect("object");
    assert_eq!(active_libtrogonai_session(Some("sess-1"), params), Some("sess-1"));
    assert_eq!(active_libtrogonai_session(Some("other"), params), None);
    assert!(parse_libtrogonai_params(None).is_err());
    assert!(parse_libtrogonai_params(Some(&serde_json::json!([]))).is_err());
}

#[test]
fn requests_that_interrupt_steer_or_replace_a_turn_do_not_wait_for_it() {
    for responsive in [
        AcpMethod::Initialize,
        AcpMethod::RequestCancel,
        AcpMethod::SessionCancel,
        AcpMethod::SessionSetMode,
        AcpMethod::SessionNew,
        AcpMethod::SessionLoad,
        AcpMethod::SessionResume,
        AcpMethod::SessionClose,
        AcpMethod::LibtrogonaiNew,
        AcpMethod::LibtrogonaiSteer,
        AcpMethod::LibtrogonaiFork,
        AcpMethod::LibtrogonaiCheckpoint,
        AcpMethod::LibtrogonaiWake,
        AcpMethod::Unknown,
    ] {
        assert!(!waits_for_active_prompt(responsive, None), "{responsive:?}");
    }
    for waiting in [
        AcpMethod::SessionList,
        AcpMethod::SessionRemove,
        AcpMethod::LibtrogonaiRestore,
    ] {
        assert!(waits_for_active_prompt(waiting, None), "{waiting:?}");
    }
}

#[test]
fn a_mode_change_is_the_only_config_change_admitted_mid_turn() {
    let method = AcpMethod::SessionSetConfigOption;
    let mode = serde_json::json!({"configId": "mode", "value": "review"});
    let model = serde_json::json!({"configId": "model", "value": "gpt-5"});

    assert!(!waits_for_active_prompt(method, Some(&mode)));
    assert!(waits_for_active_prompt(method, Some(&model)));
    // A change that names no option cannot be known to be a mode change.
    assert!(waits_for_active_prompt(method, None));
}

#[test]
fn a_second_prompt_is_not_refused_by_the_wait_rule() {
    // The rule that follows it in dispatch decides, by operation id.
    assert!(!waits_for_active_prompt(AcpMethod::SessionPrompt, None));
}

#[test]
fn set_mode_refuses_missing_params() {
    let sink = Collected::default();
    let state = crate::fixture::server_state_writing(sink.clone());
    let msg = Message {
        method: "session/set_mode".to_string(),
        ..Message::default()
    };

    handle_set_mode(&state, &msg).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Missing params\"}}}}\n",
            error_code::INVALID_PARAMS
        )]
    );
}

#[test]
fn set_mode_switches_the_active_session_and_answers_with_an_empty_object() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let msg = Message {
        method: "session/set_mode".to_string(),
        params: Some(
            serde_json::json!({ "sessionId": state.active_session.as_ref().map(|session| session.session_id.as_str()).unwrap_or("inactive"), "modeId": "review" }),
        ),
        ..Message::default()
    };

    handle_set_mode(&state, &msg).expect("answer delivered");

    let session = state.active_session.as_ref().expect("session kept");
    assert_eq!(session.settings().mode.as_str(), "review");
    assert_eq!(sink.frames(), vec!["{\"jsonrpc\":\"2.0\",\"id\":null,\"result\":{}}\n"]);
}

#[test]
fn set_mode_refuses_without_an_active_session() {
    let sink = Collected::default();
    let state = crate::fixture::server_state_writing(sink.clone());
    let msg = Message {
        method: "session/set_mode".to_string(),
        params: Some(serde_json::json!({ "sessionId": "inactive", "modeId": "review" })),
        ..Message::default()
    };

    handle_set_mode(&state, &msg).expect("answer delivered");

    assert!(state.active_session.is_none());
    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"No active session\"}}}}\n",
            error_code::INVALID_PARAMS
        )]
    );
}

#[test]
fn set_mode_refuses_a_non_string_mode_id() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let msg = Message {
        method: "session/set_mode".to_string(),
        params: Some(serde_json::json!({ "modeId": 4 })),
        ..Message::default()
    };

    handle_set_mode(&state, &msg).expect("answer delivered");

    let session = state.active_session.as_ref().expect("session kept");
    assert_eq!(session.settings().mode.as_str(), "inspect");
    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Missing modeId\"}}}}\n",
            error_code::INVALID_PARAMS
        )]
    );
}

#[test]
fn mode_requests_reject_invalid_selections_and_targets_without_mutation() {
    for method in ["session/set_mode", "session/set_config_option"] {
        for (target, selection) in [
            (None, Some(serde_json::json!("review"))),
            (Some(serde_json::json!(4)), Some(serde_json::json!("review"))),
            (Some(serde_json::json!("other")), Some(serde_json::json!("review"))),
            (Some(serde_json::json!("s1")), None),
            (Some(serde_json::json!("s1")), Some(serde_json::json!(4))),
            (Some(serde_json::json!("s1")), Some(serde_json::json!(""))),
            (Some(serde_json::json!("s1")), Some(serde_json::json!("unknown"))),
        ] {
            let sink = Collected::default();
            let mut state = crate::fixture::server_state_writing(sink.clone());
            state.connection.borrow_mut().initialized = true;
            let session = crate::fixture::active_session();
            let session_id = session.session_id.clone();
            let before = session.settings().clone();
            state.connection.borrow_mut().permission_mode = trogonai_harness_contracts::PermissionMode::Auto;
            state.active_session = Some(session.clone());
            let mut params = serde_json::json!({});
            if let Some(target) = target {
                params["sessionId"] = if target == "s1" {
                    serde_json::json!(session_id.as_str())
                } else {
                    target
                };
            }
            let key = if method == "session/set_mode" {
                "modeId"
            } else {
                "value"
            };
            if method == "session/set_config_option" {
                params["configId"] = serde_json::json!("mode");
            }
            if let Some(selection) = selection {
                params[key] = selection;
            }
            let bytes = format!(
                "{}\n",
                serde_json::json!({
                    "jsonrpc": "2.0", "id": 73, "method": method, "params": params,
                })
            )
            .into_bytes();
            let eof = CancelToken::new();
            eof.cancel();
            block_on(state.serve_async(
                Reader::new(WithheldClientInput {
                    prompt: Some(bytes),
                    eof,
                }),
                Rc::new(OkCommitBackend),
                Rc::new(NoPromptHandler),
            ));
            let reply: serde_json::Value = serde_json::from_str(&sink.frames()[0]).unwrap();
            assert_eq!(reply["error"]["code"], error_code::INVALID_PARAMS, "{method}: {params}");
            assert_eq!(session.settings().mode, before.mode);
            assert_eq!(session.settings().permission_mode, before.permission_mode);
            assert_eq!(
                state.connection.borrow().permission_mode,
                trogonai_harness_contracts::PermissionMode::Auto
            );
        }
    }
}

#[test]
fn the_removed_code_mode_is_unknown_and_leaves_shipped_policy_unchanged() {
    for (method, params) in [
        (
            "session/set_mode",
            serde_json::json!({"sessionId":"s1", "modeId":"code"}),
        ),
        (
            "session/set_config_option",
            serde_json::json!({"sessionId":"s1", "configId":"mode", "value":"code"}),
        ),
    ] {
        let sink = Collected::default();
        let mut state = crate::fixture::server_state_writing(sink.clone());
        Rc::get_mut(&mut state.cfg).unwrap().mode_registry =
            trogonai_harness_tooling::builtin_mode_set(trogonai_harness_tooling::ReadOnlyTools::none());
        state.connection.borrow_mut().initialized = true;
        state.connection.borrow_mut().permission_mode = PermissionMode::Yolo;
        let session = crate::fixture::active_session();
        initial_session_mode(&state).unwrap().apply(&session);
        let before = session.settings().clone();
        state.active_session = Some(session.clone());
        let mut params = params;
        params["sessionId"] = serde_json::json!(session.session_id.as_str());
        let msg = Message {
            id: Some(RequestId::Integer(75)),
            method: method.to_owned(),
            params: Some(params),
            ..Message::default()
        };
        let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
        let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
        block_on(dispatch(&mut state, &msg, &backend, &handler)).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&sink.frames()[0]).unwrap();
        assert_eq!(reply["error"]["code"], error_code::INVALID_PARAMS);
        assert_eq!(reply["error"]["message"], "Unknown mode");
        assert_eq!(session.settings().mode, before.mode);
        assert_eq!(session.settings().permission_mode, before.permission_mode);
        assert_eq!(state.connection.borrow().permission_mode, PermissionMode::Yolo);
    }
}

#[test]
fn mode_requests_reject_an_inactive_session() {
    for (method, params) in [
        (
            "session/set_mode",
            serde_json::json!({"sessionId":"s1", "modeId":"review"}),
        ),
        (
            "session/set_config_option",
            serde_json::json!({"sessionId":"s1", "configId":"mode", "value":"review"}),
        ),
    ] {
        let sink = Collected::default();
        let mut state = crate::fixture::server_state_writing(sink.clone());
        state.connection.borrow_mut().initialized = true;
        let msg = Message {
            id: Some(RequestId::Integer(74)),
            method: method.to_owned(),
            params: Some(params),
            ..Message::default()
        };
        let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
        let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
        block_on(dispatch(&mut state, &msg, &backend, &handler)).unwrap();
        let reply: serde_json::Value = serde_json::from_str(&sink.frames()[0]).unwrap();
        assert_eq!(reply["error"]["code"], error_code::INVALID_PARAMS);
        assert!(state.active_session.is_none());
    }
}

struct CapturedModeProbe {
    captured: Rc<RefCell<Option<crate::prompt::context::CapturedTurnPolicy>>>,
    completed: CancelToken,
}

#[async_trait(?Send)]
impl PromptHandler<OfflineTransport> for CapturedModeProbe {
    async fn handle_prompt(
        &self,
        handles: PromptHandles<OfflineTransport>,
        request: PromptRequest,
    ) -> Result<TerminalOutcome, PromptError> {
        let policy = crate::prompt::context::CapturedTurnPolicy::captured_from(&request);
        *self.captured.borrow_mut() = Some(policy.clone());
        let turn = crate::prompt::context::AcpContext::new(handles, policy.clone());
        self.completed.cancelled().await;
        let call = trogonai_harness_types::ToolCall::local(
            trogonai_harness_types::ToolCallId::new("captured-call").unwrap(),
            trogonai_harness_types::ToolName::new("read_file").unwrap(),
            "{}".to_owned(),
        );
        let parts = turn.tool_machine(&call);
        let machine = parts.machine(turn.handles().host.clock.as_ref());
        assert_eq!(machine.context.mode, policy.permission_mode);
        assert_eq!(turn.handles().session.settings().permission_mode, PermissionMode::Auto);
        assert_eq!(policy.mode, request.mode);
        assert_eq!(policy.permission_mode, request.permission_mode);
        Ok(TerminalOutcome::StopReason(StopReason::EndTurn))
    }
}

#[test]
fn mode_requests_change_future_turns_without_changing_captured_authority() {
    for method in ["session/set_mode", "session/set_config_option"] {
        let sink = Collected::default();
        let mut cfg = crate::fixture::launch_config();
        cfg.mode_registry = Modes::new(
            ModeId::new("inspect").unwrap(),
            trogonai_harness_tooling::modes::ReadOnlyTools::none(),
            [
                trogonai_harness_tooling::modes::Mode::new(ModeId::new("inspect").unwrap(), "Inspect"),
                trogonai_harness_tooling::modes::Mode::new(ModeId::new("custom-auto").unwrap(), "Custom auto")
                    .confirming(PermissionMode::Auto),
            ],
        );
        let mut state = ServerState::new(cfg, Box::new(sink.clone()), crate::fixture::server_host());
        state.connection.borrow_mut().initialized = true;
        let session = crate::fixture::active_session();
        session.settings_mut().permission_mode = PermissionMode::Ask;
        let captured = Rc::new(RefCell::new(None));
        let completed = CancelToken::new();
        let eof = CancelToken::new();
        state.active_session = Some(session.clone());
        let mode_params = if method == "session/set_mode" {
            serde_json::json!({"sessionId":session.session_id.as_str(), "modeId":"custom-auto"})
        } else {
            serde_json::json!({"sessionId":session.session_id.as_str(), "configId":"mode", "value":"custom-auto"})
        };
        let bytes = format!(
            "{}\n{}\n",
            serde_json::json!({"jsonrpc":"2.0", "id":91, "method":"session/prompt", "params":{"prompt":[{"type":"text","text":"hello"}]}}),
            serde_json::json!({"jsonrpc":"2.0", "id":92, "method":method, "params":mode_params})
        )
        .into_bytes();
        let mut serving = Box::pin(state.serve_async(
            Reader::new(WithheldClientInput {
                prompt: Some(bytes),
                eof: eof.clone(),
            }),
            Rc::new(OkCommitBackend),
            Rc::new(CapturedModeProbe {
                captured: captured.clone(),
                completed: completed.clone(),
            }),
        ));
        let mut context = std::task::Context::from_waker(futures_util::task::noop_waker_ref());
        assert!(serving.as_mut().poll(&mut context).is_pending());
        assert_eq!(session.settings().mode.as_str(), "custom-auto");
        assert_eq!(session.settings().permission_mode, PermissionMode::Auto);
        let policy = captured.borrow().clone().unwrap();
        assert_eq!(policy.mode.as_str(), "inspect");
        assert_eq!(policy.permission_mode, PermissionMode::Ask);
        let response: serde_json::Value = serde_json::from_str(&sink.frames()[0]).unwrap();
        assert!(response.get("error").is_none());
        if method == "session/set_config_option" {
            let options = response["result"]["configOptions"].as_array().unwrap();
            assert_eq!(
                options.iter().find(|entry| entry["id"] == "mode").unwrap()["currentValue"],
                "custom-auto"
            );
        }
        completed.cancel();
        assert!(serving.as_mut().poll(&mut context).is_pending());
        eof.cancel();
        assert!(serving.as_mut().poll(&mut context).is_ready());
    }
}

struct OkCommitBackend;

#[async_trait(?Send)]
impl<Transport> SessionBackend<Transport> for OkCommitBackend {
    fn unsupported_message(&self) -> &'static str {
        "Method not found"
    }

    async fn commit_model(
        &self,
        _session: &ActiveSessionState,
        _host: &ServerHost,
        _model: &ModelId,
        _speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        Ok(())
    }
}

/// A reviewer that answers nothing, so only which one is installed matters.
struct SilentReviewer;

#[async_trait]
impl trogonai_harness_permissions::AutomaticReviewer for SilentReviewer {
    async fn review<'a>(
        &self,
        _request: &trogonai_harness_permissions::classification::ReviewRequest<'a>,
    ) -> Option<trogonai_harness_permissions::Verdict> {
        None
    }
}

/// Each provider a reviewer was built for, with the token it was given.
type ReviewersAsked = Rc<RefCell<Vec<(ProviderId, Option<String>)>>>;

/// Records each provider and credential a reviewer is built for, and
/// builds one only for Codex.
fn recording_reviewer_builder(asked: ReviewersAsked) -> ReviewerBuilder {
    Rc::new(move |provider, _registry, credential| {
        asked.borrow_mut().push((
            provider,
            credential.map(|credential| credential.token.expose().to_owned()),
        ));
        (provider == ProviderId::Codex)
            .then(|| Arc::new(SilentReviewer) as Arc<dyn trogonai_harness_permissions::AutomaticReviewer>)
    })
}

struct ProviderCommitBackend;

#[async_trait(?Send)]
impl<Transport> SessionBackend<Transport> for ProviderCommitBackend {
    fn unsupported_message(&self) -> &'static str {
        "Method not found"
    }

    async fn commit_model(
        &self,
        _session: &ActiveSessionState,
        _host: &ServerHost,
        _model: &ModelId,
        _speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        Ok(())
    }

    async fn commit_provider(
        &self,
        session: &ActiveSessionState,
        _host: &ServerHost,
        provider: ProviderId,
        model: &ModelId,
        _speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        let mut settings = session.settings_mut();
        settings.provider = provider;
        settings.model = model.clone();
        Ok(())
    }
}

#[test]
fn the_reviewer_is_rebuilt_for_the_provider_and_credential_the_connection_now_holds() {
    let state = crate::fixture::server_state();
    let asked = Rc::new(RefCell::new(Vec::new()));
    {
        let mut connection = state.connection.borrow_mut();
        connection.reviewer_builder = Some(recording_reviewer_builder(Rc::clone(&asked)));
        connection.provider = ProviderId::Codex;
        connection.api_key = Some(Credential::new("codex-token").expect("a token"));
        connection.credential_source = Some(CredentialSource::ChatgptSubscription);
    }

    rebind_permission_reviewer(&state);

    assert_eq!(
        *asked.borrow(),
        vec![(ProviderId::Codex, Some("codex-token".to_owned()))]
    );
    assert!(state.connection.borrow().permission_reviewer.is_some());
}

#[test]
fn a_provider_with_no_reviewer_of_its_own_clears_the_one_left_behind() {
    let state = crate::fixture::server_state();
    let asked = Rc::new(RefCell::new(Vec::new()));
    {
        let mut connection = state.connection.borrow_mut();
        connection.reviewer_builder = Some(recording_reviewer_builder(Rc::clone(&asked)));
        connection.permission_reviewer = Some(Arc::new(SilentReviewer));
        connection.provider = ProviderId::Gateway;
    }

    rebind_permission_reviewer(&state);

    // A reviewer bound to the provider the session left would send it
    // the commands the session now runs elsewhere.
    assert!(state.connection.borrow().permission_reviewer.is_none());
    assert_eq!(asked.borrow().len(), 1);
}

#[test]
fn an_embedders_reviewer_is_left_alone() {
    let state = crate::fixture::server_state();
    state.connection.borrow_mut().permission_reviewer = Some(Arc::new(SilentReviewer));

    // No builder: the embedder's provider serves every turn and review.
    rebind_permission_reviewer(&state);

    assert!(state.connection.borrow().permission_reviewer.is_some());
}

#[test]
fn a_committed_provider_switch_rebuilds_the_reviewer_for_the_new_provider() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let session = crate::fixture::active_session();
    state.active_session = Some(session.clone());
    let asked = Rc::new(RefCell::new(Vec::new()));
    state.connection.borrow_mut().reviewer_builder = Some(recording_reviewer_builder(Rc::clone(&asked)));
    let msg = Message::default();
    let speed = crate::sessions::SessionSpeedSelection::current(&session.settings());

    let switched = block_on(commit_provider_switch(
        &mut state,
        &msg,
        &ProviderCommitBackend,
        &session,
        ProviderId::Codex,
        &ModelId::new("gpt-5").expect("a model"),
        speed,
    ))
    .expect("answer delivered");

    assert!(switched);
    assert_eq!(state.connection.borrow().provider, ProviderId::Codex);
    assert_eq!(
        asked.borrow().last().map(|(provider, _)| *provider),
        Some(ProviderId::Codex)
    );
    assert!(state.connection.borrow().permission_reviewer.is_some());
}

struct InvalidModelCommitBackend;

#[async_trait(?Send)]
impl<Transport> SessionBackend<Transport> for InvalidModelCommitBackend {
    fn unsupported_message(&self) -> &'static str {
        "Method not found"
    }

    async fn commit_model(
        &self,
        _session: &ActiveSessionState,
        _host: &ServerHost,
        _model: &ModelId,
        _speed: crate::sessions::SessionSpeedSelection,
    ) -> Result<(), ModelCommitError> {
        Err(ModelCommitError::InvalidModel)
    }
}

#[test]
fn set_config_option_refuses_missing_params() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let backend = OkCommitBackend;
    let msg = Message {
        method: "session/set_config_option".to_string(),
        ..Message::default()
    };

    block_on(handle_set_config_option(&mut state, &msg, &backend)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Missing params\"}}}}\n",
            error_code::INVALID_PARAMS
        )]
    );
}

fn set_effort(state: &mut ServerState<OfflineTransport>, value: &str) {
    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({ "configId": "effort", "value": value })),
        ..Message::default()
    };
    block_on(handle_set_config_option(state, &msg, &OkCommitBackend)).expect("answer delivered");
}

fn effort_error(sink: &Collected) -> serde_json::Value {
    let frames = sink.frames();
    let frame: serde_json::Value = serde_json::from_str(frames[0].trim_end()).expect("valid json frame");
    frame["error"].clone()
}

fn adopt_gpt4_with_efforts(state: &ServerState<OfflineTransport>, efforts: &[&str]) {
    let entry = CatalogEntry {
        name: None,
        premium_latency: trogonai_harness_types::service_tier::PremiumLatencyCapability::Unknown,
        id: ModelId::new("gpt-4").expect("valid model id"),
        model_type: "language".to_owned(),
        released: 0,
        has_tool_use: true,
        has_reasoning: true,
        reasoning_efforts: efforts.iter().map(|name| name.parse().expect("effort")).collect(),
        supports_fast_mode: false,
        has_vision: false,
        has_file_input: false,
        has_web_search: false,
        has_explicit_caching: false,
        has_implicit_caching: false,
        context_window: 0,
        max_tokens: 0,
        web_search_price: None,
    };
    state.connection.borrow_mut().capability_resolver.adopt(
        vec![entry],
        ProviderId::Gateway,
        trogonai_harness_auth::CatalogAccess::PublicOnly(
            trogonai_harness_auth::credentials::CatalogPublicOnly::NoCredential,
        ),
        state.host.clock.as_ref(),
    );
}

#[test]
fn an_effort_the_model_does_not_offer_is_refused_with_typed_capability_data() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    adopt_gpt4_with_efforts(&state, &["low", "high"]);

    set_effort(&mut state, "max");

    assert_eq!(
        effort_error(&sink),
        serde_json::json!({
            "code": error_code::INVALID_PARAMS,
            "message": "Reasoning effort is not available for the active model",
            "data": {"code": "MODEL_UNSUPPORTED_EFFORT", "model": "gpt-4", "capability": "effort"},
        })
    );
}

#[test]
fn an_effort_on_a_model_without_levels_is_refused_with_typed_capability_data() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());

    set_effort(&mut state, "high");

    let error = effort_error(&sink);
    assert_eq!(error["message"], "Reasoning effort is unavailable for the active model");
    assert_eq!(
        error["data"],
        serde_json::json!({"code": "MODEL_UNSUPPORTED_EFFORT", "model": "gpt-4", "capability": "effort"})
    );
}

#[test]
fn a_malformed_effort_is_refused_without_capability_data() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    adopt_gpt4_with_efforts(&state, &["low", "high"]);

    set_effort(&mut state, "");

    assert_eq!(
        effort_error(&sink),
        serde_json::json!({
            "code": error_code::INVALID_PARAMS,
            "message": "Invalid reasoning effort",
        })
    );
}

#[test]
fn set_config_option_model_refuses_with_no_active_session() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let backend = OkCommitBackend;
    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({ "configId": "model", "value": "gpt-4" })),
        ..Message::default()
    };

    block_on(handle_set_config_option(&mut state, &msg, &backend)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"No active session\"}}}}\n",
            error_code::INVALID_REQUEST
        )]
    );
}

#[test]
fn set_config_option_model_refuses_an_invalid_session_model_value() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let backend = OkCommitBackend;
    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({ "configId": "model", "value": "" })),
        ..Message::default()
    };

    block_on(handle_set_config_option(&mut state, &msg, &backend)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Invalid session model\"}}}}\n",
            error_code::INVALID_PARAMS
        )]
    );
}

#[test]
fn set_config_option_model_commits_and_answers_with_config_options() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let backend = OkCommitBackend;
    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({ "configId": "model", "value": "gpt-5" })),
        ..Message::default()
    };

    block_on(handle_set_config_option(&mut state, &msg, &backend)).expect("answer delivered");

    let frames = sink.frames();
    let frame: serde_json::Value = serde_json::from_str(frames[0].trim_end()).expect("valid json frame");
    assert!(frame["result"]["configOptions"].is_array());
}

#[test]
fn set_config_option_provider_without_its_key_names_the_provider_and_its_variable() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let backend = OkCommitBackend;
    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({ "configId": "provider", "value": "openrouter" })),
        ..Message::default()
    };

    block_on(handle_set_config_option(&mut state, &msg, &backend)).expect("answer delivered");

    let frames = sink.frames();
    let frame: serde_json::Value = serde_json::from_str(frames[0].trim_end()).expect("valid json frame");
    assert_eq!(frame["error"]["code"], serde_json::json!(error_code::INVALID_REQUEST));
    assert_eq!(
        frame["error"]["message"],
        serde_json::json!(
            "Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter."
        )
    );
}

/// The `mode` entry of the full option list a config change answers with.
fn answered_mode_option(sink: &Collected) -> serde_json::Value {
    let frames = sink.frames();
    let frame: serde_json::Value =
        serde_json::from_str(frames.last().expect("an answer").trim_end()).expect("valid json frame");
    frame["result"]["configOptions"]
        .as_array()
        .expect("the full option list")
        .iter()
        .find(|option| option["id"] == "mode")
        .expect("a mode option")
        .clone()
}

#[test]
fn a_mode_set_through_set_mode_is_the_mode_the_config_options_report() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let session = crate::fixture::active_session();
    state.active_session = Some(session.clone());
    assert_eq!(session.settings().mode.as_str(), "inspect");

    let set_mode = Message {
        method: "session/set_mode".to_string(),
        params: Some(serde_json::json!({
            "sessionId": session.session_id.as_str(),
            "modeId": "review",
        })),
        ..Message::default()
    };
    handle_set_mode(&state, &set_mode).expect("answer delivered");

    // An unrelated config change answers with every option, which is how a
    // client on the config option API next reads the mode.
    let change_model = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({ "configId": "model", "value": "gpt-5" })),
        ..Message::default()
    };
    block_on(handle_set_config_option(&mut state, &change_model, &OkCommitBackend)).expect("answer delivered");

    assert_eq!(answered_mode_option(&sink)["currentValue"], "review");
}

#[test]
fn a_mode_set_through_the_config_option_is_the_sessions_one_mode() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let session = crate::fixture::active_session();
    state.active_session = Some(session.clone());

    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({
            "sessionId": session.session_id.as_str(),
            "configId": "mode",
            "value": "review",
        })),
        ..Message::default()
    };
    block_on(handle_set_config_option(&mut state, &msg, &OkCommitBackend)).expect("answer delivered");

    assert_eq!(answered_mode_option(&sink)["currentValue"], "review");
    // `modes.currentModeId` on session/new, load and resume is read from
    // this same setting, so the two APIs cannot disagree.
    assert_eq!(session.settings().mode.as_str(), "review");
}

#[test]
fn set_config_option_model_reports_a_commit_that_rejects_the_model() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let backend = InvalidModelCommitBackend;
    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({ "configId": "model", "value": "gpt-5" })),
        ..Message::default()
    };

    block_on(handle_set_config_option(&mut state, &msg, &backend)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Invalid session model\"}}}}\n",
            error_code::INVALID_PARAMS
        )]
    );
}

#[test]
fn set_config_option_mode_switches_the_active_session_mode() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let backend = OkCommitBackend;
    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(
            serde_json::json!({ "sessionId": state.active_session.as_ref().unwrap().session_id.as_str(), "configId": "mode", "value": "review" }),
        ),
        ..Message::default()
    };

    block_on(handle_set_config_option(&mut state, &msg, &backend)).expect("answer delivered");

    let session = state.active_session.as_ref().expect("session kept");
    assert_eq!(session.settings().mode.as_str(), "review");
}

#[test]
fn set_config_option_with_an_unrecognised_config_id_rejects_without_mutation() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let backend = OkCommitBackend;
    let msg = Message {
        method: "session/set_config_option".to_string(),
        params: Some(serde_json::json!({ "configId": "does-not-exist", "value": "anything" })),
        ..Message::default()
    };

    block_on(handle_set_config_option(&mut state, &msg, &backend)).expect("answer delivered");

    let session = state.active_session.as_ref().expect("session kept");
    assert_eq!(session.settings().mode.as_str(), "inspect");
    assert_eq!(session.settings().model.as_str(), "gpt-4");
    let frames = sink.frames();
    let frame: serde_json::Value = serde_json::from_str(frames[0].trim_end()).expect("valid json frame");
    assert_eq!(frame["error"]["code"], error_code::INVALID_PARAMS);
}

#[test]
fn an_offer_below_every_revision_is_refused_before_anything_is_resolved() {
    let sink = Collected::default();
    let state = crate::fixture::server_state_writing(sink.clone());
    let msg = Message {
        id: Some(RequestId::Integer(1)),
        method: "initialize".to_string(),
        params: Some(serde_json::json!({ "protocolVersion": 0 })),
        ..Message::default()
    };

    block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).expect("answer delivered");

    assert!(!state.initialized());
    let frames = sink.frames();
    assert_eq!(frames.len(), 1);
    let frame: serde_json::Value = serde_json::from_str(frames[0].trim_end()).expect("valid json frame");
    assert_eq!(
        frame["error"],
        serde_json::json!({
            "code": -32022,
            "message": "Unsupported protocol version",
            "data": {"requested": 0, "supported": [1, 2]},
        })
    );
    let upstream: agent_client_protocol_schema::v2::Error =
        serde_json::from_value(frame["error"].clone()).expect("upstream reads the error");
    assert_eq!(
        upstream.code,
        agent_client_protocol_schema::v2::ErrorCode::UnsupportedProtocolVersion
    );
    let data: agent_client_protocol_schema::v2::UnsupportedProtocolVersionErrorData =
        serde_json::from_value(upstream.data.expect("the refusal carries data"))
            .expect("upstream reads the refusal's data");
    assert_eq!(
        data,
        agent_client_protocol_schema::v2::UnsupportedProtocolVersionErrorData::new(
            agent_client_protocol_schema::ProtocolVersion::from(0_u16),
            vec![
                agent_client_protocol_schema::ProtocolVersion::V1,
                agent_client_protocol_schema::ProtocolVersion::V2,
            ],
        )
    );
}

#[test]
fn initialize_without_a_home_or_credential_override_refuses_for_missing_credential() {
    let sink = Collected::default();
    let state = crate::fixture::server_state_writing(sink.clone());
    let msg = Message {
        method: "initialize".to_string(),
        params: Some(serde_json::json!({ "protocolVersion": 1 })),
        ..Message::default()
    };

    block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).expect("answer delivered");

    assert!(!state.initialized());
    let frames = sink.frames();
    let frame: serde_json::Value = serde_json::from_str(frames[0].trim_end()).expect("valid json frame");
    assert_eq!(frame["error"]["code"], serde_json::json!(error_code::INVALID_REQUEST));
    assert_eq!(
        frame["error"]["message"],
        serde_json::json!(trogonai_harness_auth::MISSING_CREDENTIAL_MESSAGE)
    );
}

#[test]
fn initialize_for_a_configured_provider_without_its_key_names_the_provider_and_its_variable() {
    let sink = Collected::default();
    let mut host = crate::fixture::server_host();
    host.files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/work"));
    let mut cfg = crate::fixture::launch_config()
        .with_home_override(PathBuf::from("/home/ada"))
        .with_workspace_root_override(PathBuf::from("/work"));
    cfg.provider_override = Some(ProviderId::parse("openrouter").expect("a configured identity"));
    let state = ServerState::new(cfg, Box::new(sink.clone()), host);
    let msg = Message {
        method: "initialize".to_string(),
        params: Some(serde_json::json!({ "protocolVersion": 1 })),
        ..Message::default()
    };

    block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).expect("answer delivered");

    assert!(!state.initialized());
    let frames = sink.frames();
    let frame: serde_json::Value = serde_json::from_str(frames[0].trim_end()).expect("valid json frame");
    assert_eq!(frame["error"]["code"], serde_json::json!(error_code::INVALID_REQUEST));
    assert_eq!(
        frame["error"]["message"],
        serde_json::json!(
            "Provider openrouter has no key. Set OPENROUTER_API_KEY, or save a key with trogonai-agent setup openrouter."
        )
    );
}

#[test]
fn initialize_accepts_host_managed_provider_without_guest_credential_bytes() {
    let sink = Collected::default();
    let cfg = crate::fixture::launch_config().with_stream_provider(Arc::new(HostManagedProvider));
    let state = ServerState::new(cfg, Box::new(sink), crate::fixture::server_host());
    let msg = Message {
        method: "initialize".to_string(),
        params: Some(serde_json::json!({ "protocolVersion": 1 })),
        ..Message::default()
    };

    block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).expect("answer delivered");

    assert!(state.initialized());
    let connection = state.connection.borrow();
    assert!(connection.api_key.is_none());
    assert_eq!(
        connection.resolved_credential.authorization(),
        Some(trogonai_harness_gateway::GatewayAuthorization::HostManaged)
    );
}

#[test]
fn initialize_honors_a_workspace_only_launch_without_guest_credentials() {
    for home in [None, Some("/home/guest")] {
        let sink = Collected::default();
        let mut host = crate::fixture::server_host();
        let mut environment = trogonai_harness_host::MapEnvironment::new();
        if let Some(home) = home {
            environment = environment.with("HOME", home);
        }
        host.environment = Arc::new(environment);
        host.files =
            Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/isolated/launch"));
        let cfg = crate::fixture::launch_config()
            .with_stream_provider(Arc::new(HostManagedProvider))
            .with_workspace_root_override(PathBuf::from("/isolated/launch"));
        let mut state = ServerState::new(cfg, Box::new(sink.clone()), host);
        let source = FragmentedClientInput {
            frames: [(
                ready_input(),
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\",\"params\":{\"protocolVersion\":1}}\n"
                    .to_vec(),
            )]
            .into(),
            eof: ready_input(),
        };
        block_on(state.serve_async(Reader::new(source), Rc::new(OkCommitBackend), Rc::new(NoPromptHandler)));

        assert!(state.initialized(), "HOME={home:?}; {:?}", sink.frames());
        let connection = state.connection.borrow();
        assert_eq!(
            connection.workspace_root.as_ref().map(|root| root.as_path()),
            Some(std::path::Path::new("/isolated/launch"))
        );
        assert!(connection.api_key.is_none());
        assert_eq!(
            connection.resolved_credential.authorization(),
            Some(trogonai_harness_gateway::GatewayAuthorization::HostManaged)
        );
    }
}

#[test]
fn initialize_resolves_the_credential_into_the_seam_shared_with_the_gateway_provider() {
    let sink = Collected::default();
    let cfg = crate::fixture::launch_config().with_credential_override("resolved-key");
    let state = ServerState::new(cfg, Box::new(sink.clone()), crate::fixture::server_host());
    let msg = Message {
        method: "initialize".to_string(),
        params: Some(serde_json::json!({ "protocolVersion": 1 })),
        ..Message::default()
    };

    block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).expect("answer delivered");

    assert!(state.initialized());
    let resolved = state
        .connection
        .borrow()
        .resolved_credential
        .credential()
        .expect("handle_initialize resolves the credential into the shared seam");
    assert_eq!(resolved.expose(), "resolved-key");
    let frames = sink.frames();
    let frame: serde_json::Value = serde_json::from_str(frames[0].trim_end()).expect("valid json frame");
    let capabilities = &frame["result"]["agentCapabilities"];
    assert_eq!(capabilities["mcpCapabilities"]["http"], true);
    assert_eq!(capabilities["mcpCapabilities"]["sse"], true);
    assert_eq!(capabilities["promptCapabilities"]["image"], true);
    assert!(capabilities["sessionCapabilities"]["list"].is_object());
}

#[test]
fn initialize_on_a_provider_with_nothing_saved_runs_on_the_launch_model_or_is_refused() {
    let initialize = |cfg: LaunchConfig<OfflineTransport>| {
        let sink = Collected::default();
        let mut host = crate::fixture::server_host();
        host.environment =
            Arc::new(trogonai_harness_host::MapEnvironment::new().with("TROGONAI_AGENT_PROVIDER", "codex"));
        host.files = Arc::new(trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/work"));
        let cfg = cfg
            .with_home_override(PathBuf::from("/home/ada"))
            .with_workspace_root_override(PathBuf::from("/work"))
            .with_credential_override("resolved-key");
        let state = ServerState::new(cfg, Box::new(sink.clone()), host);
        let msg = Message {
            method: "initialize".to_string(),
            params: Some(serde_json::json!({ "protocolVersion": 1 })),
            ..Message::default()
        };
        block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).expect("answer delivered");
        let frame: serde_json::Value = serde_json::from_str(sink.frames()[0].trim_end()).expect("valid json frame");
        (state.initialized(), frame)
    };

    let (initialized, frame) = initialize(crate::fixture::launch_config());
    assert!(!initialized);
    assert_eq!(frame["error"]["code"], serde_json::json!(error_code::INVALID_REQUEST));
    let message = frame["error"]["message"].as_str().expect("a message");
    assert!(
        message.contains("no Codex model is selected") && message.contains("--model"),
        "{frame}"
    );

    let (initialized, frame) =
        initialize(crate::fixture::launch_config().with_model_override(ModelId::new("gpt-run").expect("a model id")));
    assert!(initialized, "{frame}");
    assert!(frame["error"].is_null(), "{frame}");
}

#[test]
fn initialize_refuses_invalid_params() {
    let sink = Collected::default();
    let state = crate::fixture::server_state_writing(sink.clone());
    let msg = Message {
        method: "initialize".to_string(),
        params: Some(serde_json::json!({ "notProtocolVersion": 1 })),
        ..Message::default()
    };

    block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).expect("answer delivered");

    assert!(!state.initialized());
    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Invalid initialize params\"}}}}\n",
            error_code::INVALID_PARAMS
        )]
    );
}

#[test]
fn initialize_twice_refuses_the_second_call() {
    let sink = Collected::default();
    let state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    let msg = Message {
        method: "initialize".to_string(),
        params: Some(serde_json::json!({ "protocolVersion": 1 })),
        ..Message::default()
    };

    block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{{\"code\":{},\"message\":\"Already initialized\"}}}}\n",
            error_code::INVALID_REQUEST
        )]
    );
}

#[test]
fn current_target_os_names_a_target_this_host_supports() {
    let os = current_target_os();
    assert!(matches!(os, TargetOs::MacOs | TargetOs::Linux | TargetOs::Other));
}

#[test]
fn dispatch_refuses_uninitialized_connections_for_non_initialize_methods() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(1)),
        method: "session/new".to_string(),
        ..Message::default()
    };

    block_on(dispatch(&mut state, &msg, &backend, &handler)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{{\"code\":{},\"message\":\"Not initialized. Call initialize first.\"}}}}\n",
            error_code::INVALID_REQUEST
        )]
    );
}

#[test]
fn dispatch_reports_method_not_found_for_a_method_the_backend_does_not_carry() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(2)),
        method: "session/new".to_string(),
        ..Message::default()
    };

    block_on(dispatch(&mut state, &msg, &backend, &handler)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":2,\"error\":{{\"code\":{},\"message\":\"Method not found\"}}}}\n",
            error_code::METHOD_NOT_FOUND
        )]
    );
}

#[test]
fn dispatch_refuses_a_second_prompt_while_one_is_already_running() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    state.active_prompt = Some(running_turn());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(3)),
        method: "session/list".to_string(),
        ..Message::default()
    };

    block_on(dispatch(&mut state, &msg, &backend, &handler)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{{\"code\":{},\"message\":\"Prompt already in progress\"}}}}\n",
            error_code::INVALID_REQUEST
        )]
    );
}

fn running_turn() -> ActivePrompt {
    ActivePrompt {
        id: Some(RequestId::Integer(9)),
        future: Box::pin(std::future::pending::<TerminalOutcome>()),
        lifecycle: crate::prompt_lifecycle::PromptLifecycle::default(),
        operation: None,
    }
}

#[test]
fn an_unknown_method_is_not_found_while_a_turn_is_running() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    state.active_prompt = Some(running_turn());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(3)),
        method: "workspace/unknown".to_string(),
        ..Message::default()
    };

    block_on(dispatch(&mut state, &msg, &backend, &handler)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":3,\"error\":{{\"code\":{},\"message\":\"Method not found\"}}}}\n",
            error_code::METHOD_NOT_FOUND
        )]
    );
    assert!(state.active_prompt.is_some());
}

#[test]
fn a_prompt_for_another_session_is_refused_instead_of_run_in_the_active_one() {
    for (version, turn_running) in [
        (ProtocolVersion::V1, false),
        (ProtocolVersion::V1, true),
        (ProtocolVersion::V2, false),
        (ProtocolVersion::V2, true),
    ] {
        let sink = Collected::default();
        let mut state = crate::fixture::server_state_writing(sink.clone());
        {
            let mut connection = state.connection.borrow_mut();
            connection.initialized = true;
            connection.protocol_version = version;
        }
        state.active_session = Some(crate::fixture::active_session());
        if turn_running {
            state.active_prompt = Some(running_turn());
        }
        let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
        let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
        let msg = Message {
            id: Some(RequestId::Integer(4)),
            method: "session/prompt".to_string(),
            params: Some(serde_json::json!({
                "sessionId": "another-session",
                "prompt": [{"type": "text", "text": "hello"}]
            })),
            ..Message::default()
        };

        block_on(dispatch(&mut state, &msg, &backend, &handler)).expect("answer delivered");

        assert_eq!(
            sink.frames(),
            vec![format!(
                "{{\"jsonrpc\":\"2.0\",\"id\":4,\"error\":{{\"code\":{},\"message\":\"Session is not active\"}}}}\n",
                error_code::INVALID_PARAMS
            )],
            "{version:?}, turn running: {turn_running}"
        );
        assert!(state.held_prompts.is_empty(), "{version:?}");
        assert_eq!(
            state.active_prompt.as_ref().and_then(|active| active.id.clone()),
            turn_running.then_some(RequestId::Integer(9)),
            "{version:?}, turn running: {turn_running}"
        );
    }
}

#[test]
fn a_held_prompt_is_refused_when_its_session_is_no_longer_active() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    state.held_prompts.push_back(Message {
        id: Some(RequestId::Integer(5)),
        method: "session/prompt".to_string(),
        params: Some(serde_json::json!({
            "sessionId": "replaced-session",
            "prompt": [{"type": "text", "text": "hello"}]
        })),
        ..Message::default()
    });

    block_on(start_held_prompts(&mut state, &handler)).expect("answer delivered");

    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":5,\"error\":{{\"code\":{},\"message\":\"Session is not active\"}}}}\n",
            error_code::INVALID_PARAMS
        )]
    );
    assert!(state.active_prompt.is_none());
}

#[test]
fn dispatch_routes_the_older_steer_name_to_steering() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    state
        .active_session
        .as_ref()
        .expect("active session")
        .steering
        .begin(TurnId::new(9));
    state.active_prompt = Some(running_turn());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(30)),
        method: "libtrogonai/steer".to_owned(),
        params: Some(serde_json::json!({
            "sessionId": "test-session",
            "operationId": "turn-9",
            "messageId": "steer-1",
            "prompt": "focus on the failure"
        })),
        ..Message::default()
    };

    block_on(dispatch(&mut state, &msg, &backend, &handler)).expect("answer delivered");

    let frames = sink.frames();
    assert_eq!(frames.len(), 1);
    let queued: serde_json::Value = serde_json::from_str(&frames[0]).expect("queued response");
    assert_eq!(queued["result"], serde_json::json!({"delivery":"queued","index":1}));
}

#[test]
fn dispatch_session_cancel_answers_null_and_releases_outbound_waiters() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.connection.borrow_mut().initialized = true;
    state.active_session = Some(crate::fixture::active_session());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(4)),
        method: "session/cancel".to_string(),
        ..Message::default()
    };

    block_on(dispatch(&mut state, &msg, &backend, &handler)).expect("answer delivered");

    let session = state.active_session.as_ref().expect("session kept");
    assert!(session.cancel_flag.load(Ordering::SeqCst));
    assert_eq!(sink.frames(), vec!["{\"jsonrpc\":\"2.0\",\"id\":4,\"result\":null}\n"]);
}

#[test]
fn dispatch_routes_initialize_even_before_the_connection_is_initialized() {
    // A bare fixture has no credential for `handle_initialize` to resolve
    // (see `initialize_without_a_home_or_credential_override_refuses_for_missing_credential`
    // above), so this cannot assert a successful initialize. What it
    // pins is `dispatch`'s own contract: `initialize` is exempt from the
    // "not initialized" guard applied to every other method. Proof of
    // that routing is the response being `handle_initialize`'s own
    // missing-credential answer, not dispatch's guard answer.
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(5)),
        method: "initialize".to_string(),
        params: Some(serde_json::json!({ "protocolVersion": 1 })),
        ..Message::default()
    };

    block_on(dispatch(&mut state, &msg, &backend, &handler)).expect("answer delivered");

    assert!(!state.initialized());
    assert_eq!(
        sink.frames(),
        vec![format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":5,\"error\":{{\"code\":{},\"message\":{}}}}}\n",
            error_code::INVALID_REQUEST,
            serde_json::json!(trogonai_harness_auth::MISSING_CREDENTIAL_MESSAGE)
        )]
    );
}

#[test]
fn start_prompt_without_an_active_session_answers_the_no_active_session_error() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(6)),
        method: "session/prompt".to_string(),
        ..Message::default()
    };

    block_on(start_prompt(&mut state, &msg, &handler)).expect("answer delivered");

    assert!(state.active_prompt.is_none());
    let frames = sink.frames();
    assert_eq!(frames.len(), 1);
    assert!(frames[0].contains("\"id\":6"));
}

#[test]
fn start_prompt_stores_a_turn_that_resolves_through_the_handler() {
    let mut state = crate::fixture::server_state();
    state.active_session = Some(crate::fixture::active_session());
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let msg = Message {
        id: Some(RequestId::Integer(7)),
        method: "session/prompt".to_string(),
        params: Some(serde_json::json!({"prompt": [{"type": "text", "text": "hello"}]})),
        ..Message::default()
    };

    block_on(start_prompt(&mut state, &msg, &handler)).expect("no immediate answer");

    let active = state.active_prompt.as_ref().expect("a turn was started");
    assert_eq!(active.id, Some(RequestId::Integer(7)));

    state.reap_active_prompt_if_ready().expect("answer delivered");
    assert!(state.active_prompt.is_none());
}

#[test]
fn hosted_route_opens_one_session_without_a_home_or_backend() {
    let registry = trogonai_harness_config::Registry::parse_json(
        r#"{"localproxy":{
            "protocol":"openai-chat-completions","base_url":"http://127.0.0.1:1234",
            "auth":{"type":"bearer","env":"TEST_PROXY_KEY"},
            "model_metadata":{"test/model":{"context_window":128000,"max_output_tokens":4096}}
        }}"#,
    )
    .expect("route");
    let route = crate::hosted::HostedRoute::new(registry, Credential::new("fixture").unwrap()).unwrap();
    let sink = Collected::default();
    let mut state = route.server(OfflineTransport, Box::new(sink.clone()), crate::fixture::server_host());
    let backend: Rc<dyn SessionBackend<_>> = Rc::new(crate::session_backend::NoSessionBackend);
    let handler: Rc<dyn PromptHandler<_>> = Rc::new(NoPromptHandler);
    let mut request = |id, method: &str, params| {
        let message = Message {
            id: Some(RequestId::Integer(id)),
            method: method.to_owned(),
            params: Some(params),
            ..Message::default()
        };
        block_on(dispatch(&mut state, &message, &backend, &handler)).expect("request delivered");
        sink.frames()
            .iter()
            .map(|frame| serde_json::from_str::<serde_json::Value>(frame).unwrap())
            .find(|frame| frame["id"] == id)
            .expect("response")
    };
    let initialized = request(
        1,
        "initialize",
        serde_json::json!({
            "protocolVersion": 1, "clientCapabilities": {"_meta": {"libtrogonai": {
                "instructions": "Answer", "tools": [], "hosted": {"version": 1, "maxSteps": 1}
            }}}
        }),
    );
    assert_eq!(initialized["result"]["protocolVersion"], 1, "{initialized}");
    let params = serde_json::json!({"cwd":"/","mcpServers":[]});
    let opened = request(2, "session/new", params.clone());
    let id = opened["result"]["sessionId"].as_str().expect("session id");
    let duplicate = request(3, "session/new", params);
    assert_eq!(duplicate["error"]["code"], error_code::INVALID_PARAMS);
    assert_eq!(state.active_session_id(), Some(id));
}

#[test]
fn hosted_prompt_only_consumes_the_turn_after_validation() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let params = serde_json::json!({
        "protocolVersion": 1, "clientCapabilities": {"_meta": {"libtrogonai": {
            "instructions": "Answer", "tools": [],
            "hosted": {"version": 1, "maxSteps": 1}
        }}}
    });
    let init = parse_initialize_request(Some(&params), true, SessionMethods::NONE).expect("initialize");
    let (hosted, _, _) =
        crate::hosted::HostedTurn::parse(&init, Some(&params), Default::default()).expect("hosted turn");
    state.connection.borrow_mut().hosted = Some(hosted.into());
    let session = state.active_session_id().expect("session").to_owned();
    let prompt = |id, text: &str| Message {
        id: Some(RequestId::Integer(id)),
        method: "session/prompt".to_owned(),
        params: Some(serde_json::json!({"sessionId":session,"prompt":[{"type":"text","text":text}]})),
        ..Message::default()
    };
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let blank = prompt(1, " \t\n");
    crate::hosted::admit_request(&state, AcpMethod::SessionPrompt, blank.params.as_ref()).expect("literal text");
    block_on(start_prompt(&mut state, &blank, &handler)).expect("refusal delivered");
    assert!(state.active_prompt.is_none());
    let error: serde_json::Value = serde_json::from_str(&sink.frames()[0]).expect("prompt refusal");
    assert_eq!(error["error"]["code"], error_code::INVALID_PARAMS);

    let corrected = prompt(2, "hello");
    crate::hosted::admit_request(&state, AcpMethod::SessionPrompt, corrected.params.as_ref()).expect("retry");
    block_on(start_prompt(&mut state, &corrected, &handler)).expect("turn started");
    assert!(state.active_prompt.is_some());
    let next = prompt(3, "again");
    assert!(crate::hosted::admit_request(&state, AcpMethod::SessionPrompt, next.params.as_ref()).is_err());
    state.reap_active_prompt_if_ready().expect("answer delivered");
    assert!(state.active_prompt.is_none());
    assert!(crate::hosted::admit_request(&state, AcpMethod::SessionPrompt, next.params.as_ref()).is_err());
}

#[test]
fn identified_prompt_retries_replay_the_terminal_response() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let params = serde_json::json!({
        "prompt": [{"type": "text", "text": "hello"}],
        "_meta": {"trogonai": {"operationId": "r-turn"}}
    });
    let first = Message {
        id: Some(RequestId::Integer(7)),
        method: "session/prompt".to_owned(),
        params: Some(params.clone()),
        ..Message::default()
    };
    block_on(start_prompt(&mut state, &first, &handler)).expect("admitted");
    state.reap_active_prompt_if_ready().expect("first response");

    let retry = Message {
        id: Some(RequestId::Integer(8)),
        method: "session/prompt".to_owned(),
        params: Some(params),
        ..Message::default()
    };
    block_on(start_prompt(&mut state, &retry, &handler)).expect("replayed");

    let frames = sink.frames();
    assert_eq!(frames.len(), 2);
    assert!(frames[0].contains("\"id\":7"));
    assert!(frames[1].contains("\"id\":8"));
    assert!(
        frames
            .iter()
            .all(|frame| frame.contains("prompt handling is not available"))
    );
}

#[test]
fn identified_prompt_rejects_a_duplicate_or_changed_input_while_active() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    let params = serde_json::json!({
        "prompt": [{"type": "text", "text": "first"}],
        "_meta": {"trogonai": {"operationId": "turn-active"}}
    });
    let first = Message {
        id: Some(RequestId::Integer(10)),
        method: "session/prompt".to_owned(),
        params: Some(params.clone()),
        ..Message::default()
    };
    block_on(start_prompt(&mut state, &first, &handler)).expect("first admitted");

    let duplicate = Message {
        id: Some(RequestId::Integer(11)),
        method: "session/prompt".to_owned(),
        params: Some(params.clone()),
        ..Message::default()
    };
    block_on(start_prompt(&mut state, &duplicate, &handler)).expect("duplicate answered");

    let changed = Message {
        id: Some(RequestId::Integer(12)),
        method: "session/prompt".to_owned(),
        params: Some(serde_json::json!({
            "prompt": [{"type": "text", "text": "changed"}],
            "_meta": {"trogonai": {"operationId": "turn-active"}}
        })),
        ..Message::default()
    };
    block_on(start_prompt(&mut state, &changed, &handler)).expect("conflict answered");

    let frames = sink.frames();
    assert_eq!(frames.len(), 2);
    let active: serde_json::Value = serde_json::from_str(&frames[0]).expect("active response");
    let conflict: serde_json::Value = serde_json::from_str(&frames[1]).expect("conflict response");
    assert_eq!(active["id"], 11);
    assert_eq!(active["error"]["code"], -32020);
    assert_eq!(conflict["id"], 12);
    assert_eq!(conflict["error"]["code"], -32022);
    assert_eq!(
        state.active_prompt.as_ref().and_then(|prompt| prompt.id.as_ref()),
        Some(&RequestId::Integer(10))
    );
}

#[test]
fn ending_the_connection_leaves_a_named_turn_for_its_retry() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(WaitForClientCancellation);
    let prompt = Message {
        id: Some(RequestId::Integer(30)),
        method: "session/prompt".to_owned(),
        params: Some(serde_json::json!({
            "prompt": [{"type": "text", "text": "hello"}],
            "_meta": {"trogonai": {"operationId": "turn-cut-off"}}
        })),
        ..Message::default()
    };
    block_on(start_prompt(&mut state, &prompt, &handler)).expect("admitted");

    block_on(state.shutdown());

    // A cancelled turn would have answered the prompt, and that answer is
    // what a retry of the operation would get instead of the turn.
    assert_eq!(sink.frames(), Vec::<String>::new(), "the turn was ended as cancelled");
}

#[test]
fn cancelled_identified_prompt_replays_without_starting_another_turn() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(CancelledPromptHandler);
    let params = serde_json::json!({
        "prompt": [{"type": "text", "text": "hello"}],
        "_meta": {"trogonai": {"operationId": "turn-cancelled"}}
    });
    let first = Message {
        id: Some(RequestId::Integer(20)),
        method: "session/prompt".to_owned(),
        params: Some(params.clone()),
        ..Message::default()
    };
    block_on(start_prompt(&mut state, &first, &handler)).expect("first admitted");
    state.reap_active_prompt_if_ready().expect("first response");

    let retry = Message {
        id: Some(RequestId::Integer(21)),
        method: "session/prompt".to_owned(),
        params: Some(params),
        ..Message::default()
    };
    block_on(start_prompt(&mut state, &retry, &handler)).expect("terminal replayed");

    let frames = sink.frames();
    assert_eq!(frames.len(), 2);
    for (frame, id) in frames.iter().zip([20, 21]) {
        let response: serde_json::Value = serde_json::from_str(frame).expect("cancelled response");
        assert_eq!(response["id"], id);
        assert_eq!(response["result"]["stopReason"], "cancelled");
    }
    assert!(state.active_prompt.is_none());
}

#[test]
fn libtrogonai_steer_request_queues_binds_and_replays_its_receipt() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let active = state.active_session.as_ref().expect("active session");
    active.steering.begin(TurnId::new(9));
    let params = serde_json::json!({
        "sessionId": "test-session",
        "operationId": "turn-9",
        "messageId": "steer-1",
        "prompt": "focus on the failure"
    });
    let first = Message {
        id: Some(RequestId::Integer(30)),
        method: "_libtrogonai/steer".to_owned(),
        params: Some(params.clone()),
        ..Message::default()
    };
    block_on(handle_kernel_steer(&state, &first)).expect("steer queued");

    let mut boundary = active.steering.boundary_source();
    assert_eq!(
        boundary.take_steering_boundary(9, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::ContinueTurn(vec!["focus on the failure".to_owned()])
    );

    let retry = Message {
        id: Some(RequestId::Integer(31)),
        method: "_libtrogonai/steer".to_owned(),
        params: Some(params),
        ..Message::default()
    };
    block_on(handle_kernel_steer(&state, &retry)).expect("receipt replayed");

    let frames = sink.frames();
    assert_eq!(frames.len(), 2);
    let queued: serde_json::Value = serde_json::from_str(&frames[0]).expect("queued response");
    let applied: serde_json::Value = serde_json::from_str(&frames[1]).expect("applied response");
    assert_eq!(queued["result"], serde_json::json!({"delivery":"queued","index":1}));
    assert_eq!(applied["result"]["delivery"], "applied");
    assert_eq!(applied["result"]["index"], 1);
    assert_eq!(applied["result"]["modelCallIndex"], 1);
}

#[test]
fn libtrogonai_steer_during_a_reply_reports_the_continuing_model_call() {
    let sink = Collected::default();
    let mut state = crate::fixture::server_state_writing(sink.clone());
    state.active_session = Some(crate::fixture::active_session());
    let active = state.active_session.as_ref().expect("active session");
    active.steering.begin(TurnId::new(9));
    let mut boundary = active.steering.boundary_source();
    assert_eq!(
        boundary.take_steering_boundary(9, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::None
    );
    let interrupt = boundary.open_model_call(9).expect("an open turn");
    let params = serde_json::json!({
        "sessionId": "test-session",
        "operationId": "turn-9",
        "messageId": "steer-1",
        "prompt": "focus on the failure"
    });
    let steer = |id| Message {
        id: Some(RequestId::Integer(id)),
        method: "_libtrogonai/steer".to_owned(),
        params: Some(params.clone()),
        ..Message::default()
    };
    block_on(handle_kernel_steer(&state, &steer(30))).expect("steer queued");
    assert!(interrupt.is_claimed());

    assert_eq!(
        boundary.take_steering_boundary(9, SteeringBoundaryKind::Cancelled),
        SteeringBoundaryResult::ContinueTurn(vec!["focus on the failure".to_owned()])
    );
    boundary.close_model_call();
    assert_eq!(
        boundary.take_steering_boundary(9, SteeringBoundaryKind::Model),
        SteeringBoundaryResult::None
    );
    block_on(handle_kernel_steer(&state, &steer(31))).expect("receipt replayed");

    let frames = sink.frames();
    let applied: serde_json::Value = serde_json::from_str(&frames[1]).expect("applied response");
    assert_eq!(applied["result"]["delivery"], "applied");
    assert_eq!(applied["result"]["modelCallIndex"], 2);
}

#[test]
fn initialize_keeps_cli_premium_overrides_separate_from_durable_preferences() {
    for preference in [ServiceTierPreference::Off, ServiceTierPreference::Ultrafast] {
        let cfg = crate::fixture::launch_config()
            .with_credential_override("resolved-key")
            .with_service_tier_override(preference);
        let state = ServerState::new(cfg, Box::new(Collected::default()), crate::fixture::server_host());
        let msg = Message {
            method: "initialize".to_owned(),
            params: Some(serde_json::json!({"protocolVersion":1})),
            ..Message::default()
        };
        block_on(handle_initialize(SessionMethods::ALL, &state, &msg)).unwrap();
        assert!(state.initialized());
        let connection = state.connection.borrow();
        assert_eq!(connection.service_tier.effective(), preference);
        assert_eq!(connection.service_tier.persisted, ServiceTierPreference::Off);
    }
}

fn checkpoint_dispatch(state: &mut ServerState<OfflineTransport>, method: &str, checkpoint: Option<&str>) {
    let mut params = serde_json::json!({"sessionId":"test-session"});
    if let Some(checkpoint) = checkpoint {
        params["checkpoint"] = serde_json::json!(checkpoint);
    }
    let message = Message {
        id: Some(RequestId::Integer(71)),
        method: method.into(),
        params: Some(params),
        ..Message::default()
    };
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(OkCommitBackend);
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(NoPromptHandler);
    block_on(dispatch(state, &message, &backend, &handler)).unwrap();
}

fn checkpoint_response(sink: &Collected) -> serde_json::Value {
    serde_json::from_str(sink.frames().last().unwrap()).unwrap()
}

fn checkpoint_state(sink: Collected) -> ServerState<OfflineTransport> {
    let mut state = crate::fixture::server_state_writing(sink);
    state.connection.borrow_mut().initialized = true;
    let fixture = crate::fixture::active_session();
    state.active_session = Some(ActiveSessionState::libtrogonai(
        fixture.session_id.clone(),
        fixture.settings().clone(),
        trogonai_harness_session::runtime::SessionRuntime::new(8),
        Rc::new(crate::history_turn_committer::NoCommitter),
    ));
    state
}

#[test]
fn checkpoint_dispatch_exports_context_without_credentials_or_authority() {
    let sink = Collected::default();
    let mut state = checkpoint_state(sink.clone());
    let active = state.active_session.as_ref().unwrap();
    active.settings_mut().api_key = Some(Credential::new("credential-marker").unwrap());
    active.settings_mut().account_id = Some("private-account-marker".into());
    active
        .settings_mut()
        .session_grants
        .allow_call(&trogonai_harness_types::ToolName::new("write").unwrap(), "*");
    checkpoint_dispatch(&mut state, "_libtrogonai/checkpoint", None);
    let result = checkpoint_response(&sink);
    let decoded =
        kernel_checkpoint::decode_base64_with_context(result["result"]["checkpoint"].as_str().unwrap()).unwrap();
    let metadata = decoded.context.unwrap().to_json();
    assert_eq!(
        metadata["producer"],
        concat!("trogonai-acp/", env!("CARGO_PKG_VERSION"))
    );
    assert_eq!(metadata["model"], "gpt-4");
    assert_eq!(metadata["tool_schema_digest"].as_str().unwrap().len(), 64);
    assert_eq!(metadata.as_object().unwrap().len(), 3);
    let bytes = trogonai_harness_text::base64::decode(result["result"]["checkpoint"].as_str().unwrap()).unwrap();
    let text = String::from_utf8_lossy(&bytes);
    for excluded in [
        "credential-marker",
        "private-account-marker",
        "rust-fixture-key",
        "api_key",
        "authorization",
        "session_grants",
        "workspace_root",
    ] {
        assert!(!text.contains(excluded), "checkpoint contains {excluded}");
    }
}

#[test]
fn prior_format_checkpoint_restores_through_dispatch_with_unavailable_context() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../tests/fixtures/kernel-checkpoint-v1.json")).unwrap();
    let sink = Collected::default();
    let mut state = checkpoint_state(sink.clone());
    checkpoint_dispatch(&mut state, "_libtrogonai/restore", fixture["checkpoint"].as_str());
    let response = checkpoint_response(&sink);
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["context"]["status"], "unavailable");
    assert_eq!(response["result"]["context"]["saved"], serde_json::Value::Null);
    let active = state.active_session.as_ref().unwrap();
    assert_eq!(active.runtime.borrow().history().len(), 2);
    assert_eq!(active.kernel_turn_usage.borrow().input_tokens, Some(2));
}

#[test]
fn context_mismatch_restores_history_without_changing_model_tools_or_authority() {
    let context = CheckpointContext::from_json(&serde_json::json!({
        "producer":"other/older", "model":"other/model", "tool_schema_digest":"0".repeat(64),
    }))
    .unwrap();
    let history = vec![trogonai_harness_types::history::HistoryTurn::Assistant(Box::new(
        trogonai_harness_types::history::AssistantHistoryTurn::new(
            trogonai_harness_types::execution::UserTurn::new("remember"),
            "retained",
        ),
    ))];
    let usage = ProviderUsage {
        input_tokens: Some(17),
        ..ProviderUsage::default()
    };
    let encoded = trogonai_harness_text::base64::encode(
        &kernel_checkpoint::encode_with_context(&history, usage, Some(&context)).unwrap(),
    );
    let sink = Collected::default();
    let mut state = checkpoint_state(sink.clone());
    {
        let mut settings = state.active_session.as_ref().unwrap().settings_mut();
        settings.permission_mode = PermissionMode::Ask;
        settings
            .session_grants
            .allow_call(&trogonai_harness_types::ToolName::new("read").unwrap(), "allowed");
    }
    let settings_before = state.active_session.as_ref().unwrap().settings().clone();
    let tools_before = checkpoint_context(&state).tool_schema_digest;
    checkpoint_dispatch(&mut state, "_libtrogonai/restore", Some(&encoded));
    let response = checkpoint_response(&sink);
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["context"]["status"], "mismatch");
    assert_eq!(
        response["result"]["context"]["changed"],
        serde_json::json!(["producer", "tool_schema_digest", "model"])
    );
    let active = state.active_session.as_ref().unwrap();
    assert_eq!(active.runtime.borrow().snapshot_history(), history);
    assert_eq!(*active.kernel_turn_usage.borrow(), usage);
    let settings = active.settings();
    assert_eq!(settings.model, settings_before.model);
    assert_eq!(settings.provider, settings_before.provider);
    assert_eq!(settings.authorization, settings_before.authorization);
    assert_eq!(settings.api_key, settings_before.api_key);
    assert_eq!(settings.permission_mode, PermissionMode::Ask);
    assert_eq!(settings.permission_rules, settings_before.permission_rules);
    assert_eq!(settings.session_grants, settings_before.session_grants);
    assert_eq!(checkpoint_context(&state).tool_schema_digest, tools_before);
    drop(settings);
    checkpoint_dispatch(&mut state, "_libtrogonai/restore", Some(&encoded));
    assert_eq!(checkpoint_response(&sink)["error"]["code"], error_code::INVALID_PARAMS);
    assert_eq!(
        state
            .active_session
            .as_ref()
            .unwrap()
            .runtime
            .borrow()
            .snapshot_history(),
        history
    );
}

#[test]
fn matching_context_restores_successfully_and_reports_no_changes() {
    let sink = Collected::default();
    let mut source = checkpoint_state(sink.clone());
    checkpoint_dispatch(&mut source, "_libtrogonai/checkpoint", None);
    let checkpoint = checkpoint_response(&sink)["result"]["checkpoint"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut target = checkpoint_state(sink.clone());
    checkpoint_dispatch(&mut target, "_libtrogonai/restore", Some(&checkpoint));
    let response = checkpoint_response(&sink);
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["context"]["status"], "match");
    assert_eq!(response["result"]["context"]["changed"], serde_json::json!([]));
}

#[test]
fn a_checkpoint_from_a_newer_trogonai_is_reported_as_such() {
    let mut bytes = kernel_checkpoint::encode(&[], ProviderUsage::default()).unwrap();
    let version = u16::from_le_bytes([bytes[4], bytes[5]]) + 1;
    bytes[4..6].copy_from_slice(&version.to_le_bytes());
    let sink = Collected::default();
    let mut state = checkpoint_state(sink.clone());
    checkpoint_dispatch(
        &mut state,
        "_libtrogonai/restore",
        Some(&trogonai_harness_text::base64::encode(&bytes)),
    );
    let response = checkpoint_response(&sink);
    assert_eq!(response["error"]["code"], error_code::INVALID_PARAMS);
    assert_eq!(
        response["error"]["message"],
        "libtrogonai checkpoint was written by a newer trogonai"
    );
    assert!(state.active_session.as_ref().unwrap().kernel_fresh.get());
}

#[test]
fn invalid_context_restore_leaves_the_session_fresh_and_unchanged() {
    let mut bytes = kernel_checkpoint::encode(&[], ProviderUsage::default()).unwrap();
    let mut payload: serde_json::Value = serde_json::from_slice(&bytes[kernel_checkpoint::HEADER_BYTES..]).unwrap();
    payload["context"] = serde_json::json!({"authorization":"forged"});
    let payload = serde_json::to_vec(&payload).unwrap();
    bytes.truncate(kernel_checkpoint::HEADER_BYTES);
    bytes[8..12].copy_from_slice(&(payload.len() as u32).to_le_bytes());
    bytes[12..kernel_checkpoint::HEADER_BYTES].copy_from_slice(&sha2::Sha256::digest(&payload));
    bytes.extend(payload);
    let encoded = trogonai_harness_text::base64::encode(&bytes);
    let sink = Collected::default();
    let mut state = checkpoint_state(sink.clone());
    checkpoint_dispatch(&mut state, "_libtrogonai/restore", Some(&encoded));
    assert_eq!(checkpoint_response(&sink)["error"]["code"], error_code::INVALID_PARAMS);
    let active = state.active_session.as_ref().unwrap();
    assert!(active.kernel_fresh.get());
    assert!(active.runtime.borrow().history().is_empty());
    assert_eq!(*active.kernel_turn_usage.borrow(), ProviderUsage::default());
    assert!(active.settings().session_grants.grants().is_empty());
}

#[test]
fn changed_host_tool_schemas_report_a_mismatch_without_restoring_old_tools() {
    let sink = Collected::default();
    let mut source = checkpoint_state(sink.clone());
    source.connection.borrow_mut().host_tools_manifest = Some(serde_json::json!([{
        "name":"lookup", "description":"look up a value", "inputSchema":{"type":"object","properties":{"key":{"type":"string"}}},
    }]));
    checkpoint_dispatch(&mut source, "_libtrogonai/checkpoint", None);
    let checkpoint = checkpoint_response(&sink)["result"]["checkpoint"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut target = checkpoint_state(sink.clone());
    let current_manifest = serde_json::json!([{
        "name":"lookup", "description":"look up a value", "inputSchema":{"type":"object","properties":{"key":{"type":"number"}}},
    }]);
    target.connection.borrow_mut().host_tools_manifest = Some(current_manifest.clone());
    checkpoint_dispatch(&mut target, "_libtrogonai/restore", Some(&checkpoint));
    let response = checkpoint_response(&sink);
    assert!(response.get("error").is_none(), "{response}");
    assert_eq!(response["result"]["context"]["status"], "mismatch");
    assert_eq!(
        response["result"]["context"]["changed"],
        serde_json::json!(["tool_schema_digest"])
    );
    assert_eq!(target.connection.borrow().host_tools_manifest, Some(current_manifest));
}

#[cfg(unix)]
#[path = "tool_cancellation_tests.rs"]
mod tool_cancellation_tests;

#[path = "server_catalog_refresh_tests.rs"]
mod catalog_refresh_tests;

#[test]
fn a_replayed_provider_failure_keeps_the_code_a_client_matches_on() {
    let failed = RpcError::provider_failure(crate::jsonrpc::ProviderFailure::HttpError);

    let replayed = terminal_outcome(execution_terminal(
        ProtocolVersion::V1,
        &TerminalOutcome::RpcError(failed.clone()),
        &crate::prompt_lifecycle::PromptLifecycle::default(),
    ));

    let written = |error: &RpcError| {
        let mut writer = crate::jsonrpc::Writer::new(Collected::default());
        writer
            .write_error(Some(&RequestId::Integer(1)), error)
            .expect("the sink accepts it");
        writer.into_sink().frames()
    };
    let TerminalOutcome::RpcError(replayed) = replayed else {
        panic!("a failed prompt is replayed as an error");
    };
    assert_eq!(
        written(&replayed),
        written(&failed),
        "a retry is answered with the same error, data included"
    );
}
