//! A version 2 turn, run by the real prompt handler against a scripted
//! provider and followed frame by frame as a version 2 client reads it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use agent_client_protocol_schema::v2::{
    PromptResponse, SessionUpdate, StateUpdate, StopReason as UpstreamStopReason, UpdateSessionNotification,
};
use async_trait::async_trait;
use futures_util::stream;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_types::{FinishReason, ProviderCompletion, ProviderFailureCause};

use super::*;
use crate::prompt::handle_prompt::AcpPromptHandler;
use crate::prompt_seam::PromptHandler;
use crate::wire::ProtocolVersion;
use trogonai_harness_types::{
    Message as HistoryMessage, PersistedToolResult, PersistedToolStatus, ToolCall, ToolCallId, ToolExecutionStep,
    ToolName,
};

/// Answers every request with one finished reply.
struct Answers;

#[async_trait]
impl StreamProvider for Answers {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let completion = ProviderCompletion {
            content: Some("done".to_owned()),
            finish_reason: Some(FinishReason::Stop),
            ..ProviderCompletion::default()
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

enum FailedReply {
    BadRequest,
    Finished(FinishReason),
}

#[async_trait]
impl StreamProvider for FailedReply {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let Self::Finished(reason) = self else {
            return Err(ProviderError::BadRequest("no".to_owned()));
        };
        let completion = ProviderCompletion {
            finish_reason: Some(*reason),
            provider_failure_cause: (*reason == FinishReason::ProviderError)
                .then_some(ProviderFailureCause::NonRetryable),
            ..ProviderCompletion::default()
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

/// Answers once the gate opens, so a turn can be held open while the test
/// sends something else.
struct Gated {
    open: AtomicBool,
}

impl Gated {
    fn closed() -> Arc<Self> {
        Arc::new(Self {
            open: AtomicBool::new(false),
        })
    }

    fn open(&self) {
        self.open.store(true, Ordering::SeqCst);
    }
}

#[async_trait]
impl StreamProvider for Gated {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        futures_util::future::poll_fn(|_| {
            if self.open.load(Ordering::SeqCst) {
                std::task::Poll::Ready(())
            } else {
                std::task::Poll::Pending
            }
        })
        .await;
        Answers.stream(request).await
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

/// A connection settled on `version`, serving `provider`, with a session open.
fn connection(
    version: ProtocolVersion,
    provider: Arc<dyn StreamProvider>,
) -> (
    ServerState<OfflineTransport>,
    Collected,
    Rc<dyn SessionBackend<OfflineTransport>>,
) {
    connection_reporting(version, provider, None)
}

/// [`connection`], with `telemetry` as the host's telemetry sink.
fn connection_reporting(
    version: ProtocolVersion,
    provider: Arc<dyn StreamProvider>,
    telemetry: Option<Arc<dyn trogonai_harness_telemetry::TelemetrySink>>,
) -> (
    ServerState<OfflineTransport>,
    Collected,
    Rc<dyn SessionBackend<OfflineTransport>>,
) {
    let sink = Collected::default();
    let mut host = fixture::server_host();
    host.telemetry = telemetry;
    host.home = Some(home());
    // Every id this connection draws differs, so a test that two frames
    // share an id cannot pass by both being drawn from a fixed source.
    host.entropy = fixture::distinct_entropy();
    let config = fixture::launch_config()
        .with_stream_provider(provider)
        .with_allow_native_tools(true);
    let mut state = ServerState::new(config, Box::new(sink.clone()), host);
    {
        let mut connection = state.connection.borrow_mut();
        connection.initialized = true;
        connection.protocol_version = version;
        connection.workspace_root = Some(WorkspaceRoot::new("/work/project").expect("valid workspace root"));
        connection.api_key = Some(Credential::new("rust-fixture-key").expect("valid credential"));
        connection.selected_model = Some(ModelId::new("gpt-4").expect("valid model id"));
        connection.configured_model = Some(ModelId::new("gpt-4").expect("valid model id"));
    }
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    send(&mut state, &backend, &request(1, "session/new", json!({})));
    (state, sink, backend)
}

fn send(state: &mut ServerState<OfflineTransport>, backend: &Rc<dyn SessionBackend<OfflineTransport>>, msg: &Message) {
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(AcpPromptHandler);
    block_on(crate::server::dispatch(state, msg, backend, &handler)).expect("the answer reaches the client");
}

/// Sends a prompt carrying `blocks` as request 9 and runs its turn to the end.
/// Returns every frame written from the prompt on.
fn prompt(
    state: &mut ServerState<OfflineTransport>,
    sink: &Collected,
    backend: &Rc<dyn SessionBackend<OfflineTransport>>,
    blocks: Value,
) -> Vec<Value> {
    prompt_with(state, sink, backend, blocks, json!(null))
}

/// [`prompt`], with `meta` as the request's `_meta` when it is not null.
fn prompt_with(
    state: &mut ServerState<OfflineTransport>,
    sink: &Collected,
    backend: &Rc<dyn SessionBackend<OfflineTransport>>,
    blocks: Value,
    meta: Value,
) -> Vec<Value> {
    prompt_with_id(state, sink, backend, 9, blocks, meta)
}

/// [`prompt_with`], under the request id the test names.
fn prompt_with_id(
    state: &mut ServerState<OfflineTransport>,
    sink: &Collected,
    backend: &Rc<dyn SessionBackend<OfflineTransport>>,
    id: i64,
    blocks: Value,
    meta: Value,
) -> Vec<Value> {
    let before = sink.frames().len();
    let session_id = state
        .active_session
        .as_ref()
        .expect("a session is open")
        .session_id
        .as_str()
        .to_owned();
    let mut params = json!({"sessionId": session_id, "prompt": blocks});
    if !meta.is_null() {
        params["_meta"] = meta;
    }
    send(state, backend, &request(id, "session/prompt", params));
    block_on(state.reap_active_prompt()).expect("the turn's end reaches the client");
    sink.frames()[before..]
        .iter()
        .map(|frame| serde_json::from_str(frame).expect("a JSON frame"))
        .collect()
}

fn answers_to_prompt(frames: &[Value]) -> Vec<&Value> {
    frames.iter().filter(|frame| frame["id"] == 9).collect()
}

/// Every `session/update` in `frames`, read by upstream's version 2 types.
fn updates(frames: &[Value]) -> Vec<SessionUpdate> {
    frames
        .iter()
        .filter(|frame| frame["method"] == "session/update")
        .map(|frame| {
            serde_json::from_value::<UpdateSessionNotification>(frame["params"].clone())
                .expect("upstream v2 reads every update")
                .update
        })
        .collect()
}

fn states(updates: &[SessionUpdate]) -> Vec<&StateUpdate> {
    updates
        .iter()
        .filter_map(|update| match update {
            SessionUpdate::StateUpdate(state) => Some(state),
            _ => None,
        })
        .collect()
}

#[test]
fn a_version_two_prompt_is_answered_with_its_message_id_and_its_turn_ends_idle() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));

    let frames = prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": "hello"}]));

    let answers = answers_to_prompt(&frames);
    assert_eq!(answers.len(), 1, "{frames:#?}");
    let answer: PromptResponse =
        serde_json::from_value(answers[0]["result"].clone()).expect("upstream v2 reads the answer");
    let message_id = answer.message_id.to_string();

    let updates = updates(&frames);
    assert!(
        updates.iter().any(|update| matches!(
            update,
            SessionUpdate::UserMessageChunk(chunk) if chunk.message_id.to_string() == message_id
        )),
        "the accepted message is echoed under its id: {updates:#?}"
    );
    let states = states(&updates);
    assert!(matches!(states.first(), Some(StateUpdate::Running(_))), "{states:#?}");
    assert!(
        matches!(
            states.last(),
            Some(StateUpdate::Idle(idle)) if idle.stop_reason == Some(UpstreamStopReason::EndTurn)
        ),
        "{states:#?}"
    );
    assert_eq!(
        states
            .iter()
            .filter(|state| matches!(state, StateUpdate::Idle(_)))
            .count(),
        1
    );
    assert_eq!(
        frames.last().map(|frame| &frame["params"]["update"]["state"]),
        Some(&json!("idle")),
        "nothing about the turn follows its idle state"
    );
}

#[test]
fn a_version_two_turn_that_fails_after_acceptance_ends_idle_with_the_error() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));

    // Asking to continue a saved turn when there is none fails once the
    // message is already in the conversation.
    let frames = prompt_with(
        &mut state,
        &sink,
        &backend,
        json!([{"type": "text", "text": "carry on"}]),
        json!({"trogonai": {"continueRecovery": true}}),
    );

    let answers = answers_to_prompt(&frames);
    assert_eq!(answers.len(), 1, "{frames:#?}");
    assert!(answers[0].get("error").is_none(), "{frames:#?}");
    assert!(answers[0]["result"]["messageId"].is_string());
    let updates = updates(&frames);
    let states = states(&updates);
    let Some(StateUpdate::Idle(idle)) = states.last() else {
        panic!("the turn ends idle: {states:#?}");
    };
    assert!(
        matches!(idle.stop_reason, Some(UpstreamStopReason::Error(_))),
        "the failure rides on the idle state: {idle:?}"
    );
}

#[test]
fn a_version_two_prompt_refused_before_acceptance_is_an_error_and_never_echoed() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));

    let frames = prompt(&mut state, &sink, &backend, json!([]));

    let answers = answers_to_prompt(&frames);
    assert_eq!(answers.len(), 1, "{frames:#?}");
    assert_eq!(answers[0]["error"]["code"], error_code::INVALID_PARAMS);
    let updates = updates(&frames);
    assert!(
        updates.iter().all(|update| !matches!(
            update,
            SessionUpdate::UserMessageChunk(_) | SessionUpdate::StateUpdate(_)
        )),
        "{updates:#?}"
    );
}

#[test]
fn a_version_two_turn_the_provider_fails_ends_idle_with_an_error_not_a_refusal() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(FailedReply::BadRequest));

    let frames = prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": "hello"}]));

    assert!(answers_to_prompt(&frames)[0]["result"]["messageId"].is_string());
    let ended = frames
        .iter()
        .rev()
        .find(|frame| frame["params"]["update"]["sessionUpdate"] == "state_update")
        .map(|frame| &frame["params"]["update"])
        .expect("the turn reports its end");
    assert_eq!(ended["stopReason"], "error", "{ended:#}");
    assert_eq!(
        ended["error"]["data"]["code"],
        crate::jsonrpc::ProviderFailure::HttpError.code(),
        "{ended:#}"
    );
}

#[test]
fn provider_error_reaches_the_wire_on_both_revisions() {
    for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
        let provider = Arc::new(FailedReply::Finished(FinishReason::ProviderError));
        let (mut state, sink, backend) = connection(version, provider);
        let frames = prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": "hello"}]));

        let answers = answers_to_prompt(&frames);
        assert_eq!(answers.len(), 1, "{version:?}: {frames:#?}");
        let error = match version {
            ProtocolVersion::V1 => {
                assert!(answers[0].get("result").is_none(), "{frames:#?}");
                &answers[0]["error"]
            }
            ProtocolVersion::V2 => {
                assert!(answers[0].get("error").is_none(), "{frames:#?}");
                assert!(answers[0]["result"]["messageId"].is_string(), "{frames:#?}");
                let end = &frames.last().expect("the turn reports its end")["params"]["update"];
                assert_eq!(end["sessionUpdate"], "state_update", "{frames:#?}");
                assert_eq!(end["state"], "idle", "{frames:#?}");
                assert_eq!(end["stopReason"], "error", "{frames:#?}");
                &end["error"]
            }
        };
        assert_eq!(error["data"]["code"], "PROVIDER_ERROR", "{version:?}: {frames:#?}");
    }
}

#[test]
fn a_filtered_completion_still_reports_refusal_on_both_revisions() {
    for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
        let provider = Arc::new(FailedReply::Finished(FinishReason::ContentFilter));
        let (mut state, sink, backend) = connection(version, provider);
        let frames = prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": "hello"}]));

        let answers = answers_to_prompt(&frames);
        assert_eq!(answers.len(), 1, "{version:?}: {frames:#?}");
        let end = match version {
            ProtocolVersion::V1 => &answers[0]["result"],
            ProtocolVersion::V2 => &frames.last().expect("the turn reports its end")["params"]["update"],
        };
        assert_eq!(end["stopReason"], "refusal", "{version:?}: {frames:#?}");
        assert!(end.get("error").is_none(), "{version:?}: {frames:#?}");
    }
}

/// [`Answers`], counting every request that reached the model.
#[derive(Default)]
struct CountsRequests {
    requests: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl StreamProvider for CountsRequests {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.fetch_add(1, Ordering::SeqCst);
        Answers.stream(request).await
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[test]
fn a_prompt_of_only_spaces_is_refused_before_the_model_and_the_session_still_answers_the_next_one() {
    for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
        let provider = Arc::new(CountsRequests::default());
        let (mut state, sink, backend) = connection(version, provider.clone());

        let frames = prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": "   "}]));

        let answers = answers_to_prompt(&frames);
        assert_eq!(answers.len(), 1, "{version:?}: {frames:#?}");
        assert_eq!(answers[0]["error"]["code"], error_code::INVALID_PARAMS, "{version:?}");
        assert_eq!(answers[0]["error"]["message"], "The prompt is empty", "{version:?}");
        assert_eq!(
            provider.requests.load(Ordering::SeqCst),
            0,
            "{version:?}: no model call"
        );

        let frames = prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": "hello"}]));

        let answers = answers_to_prompt(&frames);
        assert_eq!(answers.len(), 1, "{version:?}: {frames:#?}");
        assert!(answers[0]["error"].is_null(), "{version:?}: {frames:#?}");
        assert_eq!(provider.requests.load(Ordering::SeqCst), 1, "{version:?}");
    }
}

#[test]
fn a_prompt_with_no_block_is_refused_before_the_model_and_the_session_still_answers_the_next_one() {
    for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
        let provider = Arc::new(CountsRequests::default());
        let (mut state, sink, backend) = connection(version, provider.clone());

        let frames = prompt(&mut state, &sink, &backend, json!([]));

        let answers = answers_to_prompt(&frames);
        assert_eq!(answers.len(), 1, "{version:?}: {frames:#?}");
        assert_eq!(answers[0]["error"]["code"], error_code::INVALID_PARAMS, "{version:?}");
        assert_eq!(
            provider.requests.load(Ordering::SeqCst),
            0,
            "{version:?}: no model call"
        );

        let frames = prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": "hello"}]));

        let answers = answers_to_prompt(&frames);
        assert_eq!(answers.len(), 1, "{version:?}: {frames:#?}");
        assert!(answers[0]["error"].is_null(), "{version:?}: {frames:#?}");
        assert_eq!(provider.requests.load(Ordering::SeqCst), 1, "{version:?}");
    }
}

#[test]
fn a_refused_empty_prompt_leaves_its_operation_id_free_for_the_prompt_that_follows() {
    let provider = Arc::new(CountsRequests::default());
    let (mut state, sink, backend) = connection(ProtocolVersion::V1, provider.clone());
    let meta = json!({"trogonai": {"operationId": "op-1"}});

    let frames = prompt_with(&mut state, &sink, &backend, json!([]), meta.clone());
    assert_eq!(
        answers_to_prompt(&frames)[0]["error"]["code"],
        error_code::INVALID_PARAMS,
        "{frames:#?}"
    );

    // Had the refusal been recorded under the id, a different prompt would be
    // told the id was already used.
    let frames = prompt_with(
        &mut state,
        &sink,
        &backend,
        json!([{"type": "text", "text": "hello"}]),
        meta,
    );
    let answers = answers_to_prompt(&frames);
    assert!(answers[0]["error"].is_null(), "{frames:#?}");
    assert_eq!(provider.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn blank_text_beside_a_resource_link_still_runs_a_turn() {
    let provider = Arc::new(CountsRequests::default());
    let (mut state, sink, backend) = connection(ProtocolVersion::V1, provider.clone());

    let frames = prompt(
        &mut state,
        &sink,
        &backend,
        json!([
            {"type": "text", "text": "  "},
            {"type": "resource_link", "uri": "https://example.test/doc", "name": "doc"}
        ]),
    );

    let answers = answers_to_prompt(&frames);
    assert_eq!(answers[0]["result"]["stopReason"], "end_turn", "{frames:#?}");
    assert_eq!(provider.requests.load(Ordering::SeqCst), 1);
}

#[test]
fn a_version_one_prompt_is_still_answered_when_its_turn_ends() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V1, Arc::new(Answers));

    let frames = prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": "hello"}]));

    let answers = answers_to_prompt(&frames);
    assert_eq!(answers.len(), 1, "{frames:#?}");
    assert_eq!(answers[0]["result"]["stopReason"], "end_turn");
    assert!(
        frames
            .iter()
            .all(|frame| frame["params"]["update"]["sessionUpdate"] != "state_update"),
        "{frames:#?}"
    );
    assert_eq!(frames.last(), Some(answers[0]), "the answer is the turn's last frame");
}

#[test]
fn a_turn_waiting_on_the_person_requires_action_once_and_runs_again_after() {
    let (state, sink, _backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let handles = state.prompt_handles().expect("a session is open");
    handles
        .lifecycle
        .accept(&handles, Some(&RequestId::Integer(9)), "hello")
        .expect("accepted");
    let before = sink.frames().len();

    // Two questions overlap: the state changes once on the way in and once
    // on the way out.
    handles.lifecycle.begin_person_wait(&handles.writer);
    handles.lifecycle.begin_person_wait(&handles.writer);
    handles.lifecycle.end_person_wait(&handles.writer, true);
    handles.lifecycle.end_person_wait(&handles.writer, true);
    // A wait the turn will not resume from leaves the idle state to the end.
    handles.lifecycle.begin_person_wait(&handles.writer);
    handles.lifecycle.end_person_wait(&handles.writer, false);

    let frames: Vec<Value> = sink.frames()[before..]
        .iter()
        .map(|frame| serde_json::from_str(frame).expect("a JSON frame"))
        .collect();
    let said: Vec<&str> = frames
        .iter()
        .map(|frame| frame["params"]["update"]["state"].as_str().expect("a state update"))
        .collect();
    assert_eq!(said, ["requires_action", "running", "requires_action"]);
}

#[test]
fn a_version_one_turn_reports_no_state_while_it_waits_on_the_person() {
    let (state, sink, _backend) = connection(ProtocolVersion::V1, Arc::new(Answers));
    let handles = state.prompt_handles().expect("a session is open");
    let before = sink.frames().len();

    handles
        .lifecycle
        .accept(&handles, Some(&RequestId::Integer(9)), "hello")
        .expect("nothing to accept on version 1");
    handles.lifecycle.begin_person_wait(&handles.writer);
    handles.lifecycle.end_person_wait(&handles.writer, true);

    assert_eq!(sink.frames().len(), before);
    assert_eq!(handles.lifecycle.accepted_message_id(), None);
}

fn session_id(state: &ServerState<OfflineTransport>) -> String {
    state
        .active_session
        .as_ref()
        .expect("a session is open")
        .session_id
        .as_str()
        .to_owned()
}

fn prompt_request(id: i64, session_id: &str, text: &str) -> Message {
    request(
        id,
        "session/prompt",
        json!({"sessionId": session_id, "prompt": [{"type": "text", "text": text}]}),
    )
}

fn frames_from(sink: &Collected, before: usize) -> Vec<Value> {
    sink.frames()[before..]
        .iter()
        .map(|frame| serde_json::from_str(frame).expect("a JSON frame"))
        .collect()
}

fn position(frames: &[Value], found: impl Fn(&Value) -> bool) -> usize {
    frames
        .iter()
        .position(found)
        .unwrap_or_else(|| panic!("no such frame in {frames:#?}"))
}

fn is_idle(frame: &Value) -> bool {
    frame["params"]["update"]["state"] == "idle"
}

#[test]
fn session_status_answers_during_a_prompt_and_does_not_reopen_a_saved_session() {
    for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
        let gate = Gated::closed();
        let (mut state, sink, backend) = connection(version, gate.clone());
        let session = session_id(&state);
        let params = json!({"sessionId": session});
        send(&mut state, &backend, &prompt_request(9, &session, "hello"));
        send(&mut state, &backend, &request(10, "session/status", params.clone()));
        let result = &response_with_id(&sink, 10)["result"];
        assert_eq!(result["status"], "open");
        match version {
            ProtocolVersion::V1 => assert!(result.get("state").is_none()),
            ProtocolVersion::V2 => {
                let status: agent_client_protocol_schema::v2::SessionStatusResponse =
                    serde_json::from_value(result.clone()).expect("version 2 session status");
                assert!(matches!(status.state, Some(StateUpdate::Running(_))));
            }
        }
        assert!(state.active_prompt.is_some());

        let unknown = json!({"sessionId": "unknown"});
        send(&mut state, &backend, &request(11, "session/status", unknown.clone()));
        let error = &response_with_id(&sink, 11)["error"];
        assert_eq!(error["code"], -32002);
        assert_eq!(error["data"], unknown);
        assert_eq!(session_id(&state), session);
        assert!(state.active_prompt.is_some());

        if version == ProtocolVersion::V2 {
            let lifecycle = state.active_prompt.as_ref().expect("active prompt").lifecycle.clone();
            lifecycle.begin_person_wait(&state.writer);
            send(&mut state, &backend, &request(14, "session/status", params.clone()));
            assert_eq!(
                response_with_id(&sink, 14)["result"]["state"]["state"],
                "requires_action"
            );
            lifecycle.end_person_wait(&state.writer, true);
        }
        gate.open();
        block_on(state.reap_active_prompt()).expect("turn ends");
        if version == ProtocolVersion::V2 {
            send(&mut state, &backend, &request(15, "session/status", params.clone()));
            assert_eq!(response_with_id(&sink, 15)["result"]["state"]["state"], "idle");
        }
        send(&mut state, &backend, &request(12, "session/close", params.clone()));
        send(&mut state, &backend, &request(13, "session/status", params));
        assert_eq!(response_with_id(&sink, 13)["result"]["status"], "saved");
        assert!(state.active_session_id().is_none());
    }
}

#[test]
fn a_version_two_prompt_sent_during_a_turn_waits_and_is_accepted_after_it() {
    let gate = Gated::closed();
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, gate.clone());
    let session = session_id(&state);
    let before = sink.frames().len();

    send(&mut state, &backend, &prompt_request(9, &session, "first"));
    send(&mut state, &backend, &prompt_request(10, &session, "second"));

    assert_eq!(state.held_prompts.len(), 1, "the second prompt is held");
    assert!(
        frames_from(&sink, before).iter().all(|frame| frame["id"] != 10),
        "a held prompt is not answered before its message is accepted"
    );

    gate.open();
    block_on(state.reap_active_prompt()).expect("the first turn ends");
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(AcpPromptHandler);
    block_on(crate::server::start_held_prompts(&mut state, &handler)).expect("the held prompt starts");
    block_on(state.reap_active_prompt()).expect("the second turn ends");

    let frames = frames_from(&sink, before);
    let first_idle = position(&frames, is_idle);
    let second_answer = position(&frames, |frame| frame["id"] == 10);
    assert!(frames[second_answer]["result"]["messageId"].is_string(), "{frames:#?}");
    assert!(
        first_idle < second_answer,
        "the first turn ends before the second message is accepted: {frames:#?}"
    );
    assert_eq!(frames.iter().filter(|frame| is_idle(frame)).count(), 2);
    assert!(state.held_prompts.is_empty());
}

#[test]
fn cancelling_a_version_two_turn_answers_the_prompts_held_behind_it_as_cancelled() {
    let gate = Gated::closed();
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, gate.clone());
    let session = session_id(&state);
    send(&mut state, &backend, &prompt_request(9, &session, "first"));
    send(&mut state, &backend, &prompt_request(10, &session, "second"));
    let before = sink.frames().len();

    send(
        &mut state,
        &backend,
        &request(11, "session/cancel", json!({"sessionId": session})),
    );
    gate.open();
    block_on(state.reap_active_prompt()).expect("the cancelled turn ends");

    let frames = frames_from(&sink, before);
    let held = position(&frames, |frame| frame["id"] == 10);
    assert_eq!(frames[held]["error"]["code"], error_code::REQUEST_CANCELLED);
    assert!(state.held_prompts.is_empty());
    assert_eq!(
        frames.iter().filter(|frame| is_idle(frame)).count(),
        1,
        "only the turn that ran reports idle: {frames:#?}"
    );
}

#[test]
fn a_held_version_two_prompt_the_client_cancels_is_answered_as_cancelled() {
    let gate = Gated::closed();
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, gate.clone());
    let session = session_id(&state);
    send(&mut state, &backend, &prompt_request(9, &session, "first"));
    send(&mut state, &backend, &prompt_request(10, &session, "second"));
    let before = sink.frames().len();

    state.handle_request_cancellation(Some(&json!({"requestId": 10})));

    let frames = frames_from(&sink, before);
    assert_eq!(frames.len(), 1, "{frames:#?}");
    assert_eq!(frames[0]["id"], 10);
    assert_eq!(frames[0]["error"]["code"], error_code::REQUEST_CANCELLED);
    assert!(state.held_prompts.is_empty());
    assert!(state.active_prompt.is_some(), "the running turn is untouched");
    gate.open();
    block_on(state.reap_active_prompt()).expect("the first turn ends");
}

#[test]
fn a_version_one_prompt_sent_during_a_turn_is_still_refused() {
    let gate = Gated::closed();
    let (mut state, sink, backend) = connection(ProtocolVersion::V1, gate.clone());
    let session = session_id(&state);
    send(&mut state, &backend, &prompt_request(9, &session, "first"));
    let before = sink.frames().len();

    send(&mut state, &backend, &prompt_request(10, &session, "second"));

    let frames = frames_from(&sink, before);
    assert_eq!(frames[0]["id"], 10);
    assert_eq!(frames[0]["error"]["message"], "Prompt already in progress");
    assert!(state.held_prompts.is_empty());
    gate.open();
    block_on(state.reap_active_prompt()).expect("the first turn ends");
}

#[test]
fn cancelling_a_version_two_turn_cancels_each_question_still_waiting_on_the_client() {
    let (mut state, sink, _backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let asked = state
        .outbound
        .begin_permission_request()
        .expect("a question can be asked");
    let before = sink.frames().len();

    state.handle_cancel();

    let frames = frames_from(&sink, before);
    assert_eq!(
        frames,
        [json!({"jsonrpc": "2.0", "method": "$/cancel_request", "params": {"requestId": asked}})]
    );
}

#[test]
fn cancelling_a_version_one_turn_sends_the_client_nothing() {
    let (mut state, sink, _backend) = connection(ProtocolVersion::V1, Arc::new(Answers));
    let _asked = state
        .outbound
        .begin_permission_request()
        .expect("a question can be asked");
    let before = sink.frames().len();

    state.handle_cancel();

    assert_eq!(sink.frames().len(), before);
}

fn keyed_prompt(id: i64, session_id: &str, text: &str, key: &str) -> Message {
    request(
        id,
        "session/prompt",
        json!({
            "sessionId": session_id,
            "prompt": [{"type": "text", "text": text}],
            "idempotencyKey": key,
        }),
    )
}

fn message_id_answering(frames: &[Value], id: i64) -> String {
    let answer = position(frames, |frame| frame["id"] == id);
    frames[answer]["result"]["messageId"]
        .as_str()
        .unwrap_or_else(|| panic!("request {id} is answered with a message id: {frames:#?}"))
        .to_owned()
}

#[test]
fn a_version_two_retry_of_an_accepted_prompt_gets_the_same_message_id_and_no_second_turn() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    let before = sink.frames().len();
    send(&mut state, &backend, &keyed_prompt(9, &session, "hello", "k1"));
    block_on(state.reap_active_prompt()).expect("the turn ends");
    let first = message_id_answering(&frames_from(&sink, before), 9);
    let after_first = sink.frames().len();

    send(&mut state, &backend, &keyed_prompt(10, &session, "hello", "k1"));
    block_on(state.reap_active_prompt()).expect("nothing to reap");

    let frames = frames_from(&sink, after_first);
    assert_eq!(frames.len(), 1, "a retry is only answered: {frames:#?}");
    assert_eq!(message_id_answering(&frames, 10), first);
}

#[test]
fn a_version_two_retry_of_the_running_turn_is_answered_with_its_message_id() {
    let gate = Gated::closed();
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, gate.clone());
    let session = session_id(&state);
    let before = sink.frames().len();
    send(&mut state, &backend, &keyed_prompt(9, &session, "hello", "k1"));
    // The turn has to have accepted its message before a retry can be
    // answered with its id; a dispatch polls it that far.
    send(&mut state, &backend, &request(20, "session/list", json!({})));
    let first = message_id_answering(&frames_from(&sink, before), 9);

    send(&mut state, &backend, &keyed_prompt(10, &session, "hello", "k1"));

    assert!(state.held_prompts.is_empty(), "a retry is not held");
    assert_eq!(message_id_answering(&frames_from(&sink, before), 10), first);
    gate.open();
    block_on(state.reap_active_prompt()).expect("the turn ends");
    assert_eq!(
        frames_from(&sink, before).iter().filter(|frame| is_idle(frame)).count(),
        1,
        "one turn ran"
    );
}

#[test]
fn a_version_two_key_reused_for_a_different_prompt_is_invalid_params() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    send(&mut state, &backend, &keyed_prompt(9, &session, "hello", "k1"));
    block_on(state.reap_active_prompt()).expect("the turn ends");
    let before = sink.frames().len();

    send(&mut state, &backend, &keyed_prompt(10, &session, "goodbye", "k1"));

    let frames = frames_from(&sink, before);
    assert_eq!(frames.len(), 1, "{frames:#?}");
    assert_eq!(frames[0]["error"]["code"], error_code::INVALID_PARAMS);
}

#[test]
fn a_version_two_prompt_refused_before_acceptance_leaves_its_key_free_to_run_again() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    let refused = request(
        9,
        "session/prompt",
        json!({"sessionId": session, "prompt": [{"type": "text", "text": " "}], "idempotencyKey": "k1"}),
    );
    let before = sink.frames().len();
    send(&mut state, &backend, &refused);
    block_on(state.reap_active_prompt()).expect("the refusal is delivered");
    assert_eq!(
        frames_from(&sink, before)[0]["error"]["code"],
        error_code::INVALID_PARAMS
    );

    let operation = crate::prompt::operation::prompt_operation(
        ProtocolVersion::V2,
        refused.params.as_ref(),
        &state
            .active_session
            .as_ref()
            .expect("a session is open")
            .settings()
            .mode,
        state
            .active_session
            .as_ref()
            .expect("a session is open")
            .settings()
            .permission_mode,
    )
    .expect("a valid key")
    .expect("the prompt names an operation");
    let policy = Rc::clone(
        &state
            .active_session
            .as_ref()
            .expect("a session is open")
            .execution_policy,
    );
    let admission = block_on(trogonai_harness_contracts::ExecutionPolicy::admit(
        &*policy,
        &operation.id,
        operation.fingerprint,
    ))
    .expect("the policy answers");
    assert!(
        matches!(admission, trogonai_harness_contracts::ExecutionAdmission::Execute),
        "the refusal never admitted the key, so the same prompt runs as a first attempt: {admission:?}"
    );
}

#[test]
fn a_malformed_version_two_idempotency_key_is_refused() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    let before = sink.frames().len();

    send(
        &mut state,
        &backend,
        &request(
            9,
            "session/prompt",
            json!({"sessionId": session, "prompt": [{"type": "text", "text": "hi"}], "idempotencyKey": ""}),
        ),
    );

    let frames = frames_from(&sink, before);
    assert_eq!(frames[0]["id"], 9);
    assert_eq!(frames[0]["error"]["code"], error_code::INVALID_PARAMS);
}

#[test]
fn a_version_two_turn_keeps_the_id_its_message_was_accepted_under_and_replays_it() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    let before = sink.frames().len();
    send(&mut state, &backend, &prompt_request(9, &session, "hello"));
    block_on(state.reap_active_prompt()).expect("the turn ends");
    let accepted = message_id_answering(&frames_from(&sink, before), 9);

    let turn = state
        .active_session
        .as_ref()
        .expect("a session is open")
        .runtime
        .borrow()
        .history()
        .last()
        .cloned()
        .expect("the turn is in the history");
    assert_eq!(
        turn.user()
            .and_then(|user| user.message_id.as_ref())
            .map(|id| id.as_str().to_owned()),
        Some(accepted.clone()),
        "the history keeps the accepted id"
    );

    let replayed = sink.frames().len();
    super::send_history_turn_as_updates(&state, &session, &turn, &mut super::SavedOutputSources::new())
        .expect("the turn replays");
    let echoed: Vec<String> = frames_from(&sink, replayed)
        .iter()
        .filter(|frame| frame["params"]["update"]["sessionUpdate"] == "user_message_chunk")
        .map(|frame| {
            frame["params"]["update"]["messageId"]
                .as_str()
                .expect("a message id")
                .to_owned()
        })
        .collect();
    assert_eq!(echoed, [accepted], "the replay names the message the same way");
}

#[test]
fn a_version_one_turn_keeps_no_message_id() {
    let (mut state, _sink, backend) = connection(ProtocolVersion::V1, Arc::new(Answers));
    let session = session_id(&state);
    send(&mut state, &backend, &prompt_request(9, &session, "hello"));
    block_on(state.reap_active_prompt()).expect("the turn ends");

    let active = state.active_session.as_ref().expect("a session is open");
    let runtime = active.runtime.borrow();
    let turn = runtime.history().last().expect("the turn is in the history");
    assert_eq!(turn.user().and_then(|user| user.message_id.as_ref()), None);
}

fn resume(id: i64, session_id: &str, replay_from: Value) -> Message {
    let mut params = json!({"sessionId": session_id});
    if !replay_from.is_null() {
        params["replayFrom"] = replay_from;
    }
    request(id, "session/resume", params)
}

fn update_kind(frame: &Value) -> Option<&str> {
    frame["params"]["update"]["sessionUpdate"].as_str()
}

/// Runs one accepted turn and returns the id its message was accepted under.
fn one_turn(
    state: &mut ServerState<OfflineTransport>,
    sink: &Collected,
    backend: &Rc<dyn SessionBackend<OfflineTransport>>,
    session: &str,
) -> String {
    let before = sink.frames().len();
    send(state, backend, &prompt_request(9, session, "hello"));
    block_on(state.reap_active_prompt()).expect("the turn ends");
    message_id_answering(&frames_from(sink, before), 9)
}

/// Checks a version 2 resume that replayed: the message comes back under
/// `accepted`, `replay_complete` follows the replay, the current state
/// follows that, and the response comes last.
fn assert_replayed_resume(frames: &[Value], accepted: &str, response_id: i64) {
    let echoed: Vec<&str> = frames
        .iter()
        .filter(|frame| update_kind(frame) == Some("user_message_chunk"))
        .map(|frame| frame["params"]["update"]["messageId"].as_str().expect("an id"))
        .collect();
    assert_eq!(echoed, [accepted], "{frames:#?}");
    let last_chunk = frames
        .iter()
        .rposition(|frame| update_kind(frame).is_some_and(|kind| kind.ends_with("_chunk")))
        .expect("something was replayed");
    let complete = position(frames, |frame| update_kind(frame) == Some("replay_complete"));
    let idle = position(frames, is_idle);
    let response = position(frames, |frame| frame["id"] == response_id);
    assert!(last_chunk < complete, "{frames:#?}");
    assert!(complete < idle, "{frames:#?}");
    assert!(idle < response, "{frames:#?}");
    assert_eq!(
        frames
            .iter()
            .filter(|frame| update_kind(frame) == Some("replay_complete"))
            .count(),
        1
    );
    assert!(frames[response]["result"].is_object(), "{frames:#?}");
}

#[test]
fn a_version_two_resume_from_the_start_replays_the_open_session_under_its_ids() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    let accepted = one_turn(&mut state, &sink, &backend, &session);
    let before = sink.frames().len();

    send(&mut state, &backend, &resume(30, &session, json!({"type": "start"})));

    assert_replayed_resume(&frames_from(&sink, before), &accepted, 30);
}

#[test]
fn a_version_two_resume_from_the_start_replays_a_stored_session_under_its_ids() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    let accepted = one_turn(&mut state, &sink, &backend, &session);
    send(
        &mut state,
        &backend,
        &request(29, "session/close", json!({"sessionId": session})),
    );
    assert!(state.active_session.is_none(), "the session was closed");
    let before = sink.frames().len();

    send(&mut state, &backend, &resume(30, &session, json!({"type": "start"})));

    // Read back from the session's own log, the message keeps its id.
    assert_replayed_resume(&frames_from(&sink, before), &accepted, 30);
}

#[test]
fn a_version_two_resume_without_a_cursor_replays_nothing_and_reports_idle() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    one_turn(&mut state, &sink, &backend, &session);
    let before = sink.frames().len();

    send(&mut state, &backend, &resume(30, &session, json!(null)));

    let frames = frames_from(&sink, before);
    assert!(
        frames.iter().all(|frame| {
            !matches!(
                update_kind(frame),
                Some("user_message_chunk" | "agent_message_chunk" | "replay_complete")
            )
        }),
        "{frames:#?}"
    );
    let idle = position(&frames, is_idle);
    let response = position(&frames, |frame| frame["id"] == 30);
    assert!(idle < response, "the current state comes before the response");
}

#[test]
fn a_version_two_resume_with_a_cursor_it_cannot_follow_is_invalid_params() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    let before = sink.frames().len();

    send(
        &mut state,
        &backend,
        &resume(30, &session, json!({"type": "message", "messageId": "m1"})),
    );

    let frames = frames_from(&sink, before);
    assert_eq!(frames.len(), 1, "{frames:#?}");
    assert_eq!(frames[0]["error"]["code"], error_code::INVALID_PARAMS);
}

#[test]
fn a_version_two_client_cannot_call_session_load() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));
    let session = session_id(&state);
    let before = sink.frames().len();

    send(
        &mut state,
        &backend,
        &request(30, "session/load", json!({"sessionId": session})),
    );

    let frames = frames_from(&sink, before);
    assert_eq!(frames[0]["error"]["code"], error_code::METHOD_NOT_FOUND);
}

#[test]
fn a_version_one_resume_sends_no_version_two_state() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V1, Arc::new(Answers));
    let session = session_id(&state);
    let before = sink.frames().len();

    send(&mut state, &backend, &resume(30, &session, json!({"type": "start"})));

    let frames = frames_from(&sink, before);
    assert!(
        frames
            .iter()
            .all(|frame| { !matches!(update_kind(frame), Some("state_update" | "replay_complete")) }),
        "{frames:#?}"
    );
}

/// The caller's span, as the W3C recommendation's own example spells it.
const CALLER_TRACEPARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";

fn started_turns(
    sink: &trogonai_harness_telemetry::CapturingTelemetrySink,
) -> Vec<trogonai_harness_telemetry::TurnStartedRecord> {
    sink.records()
        .into_iter()
        .filter_map(|record| match record {
            trogonai_harness_telemetry::TelemetryRecord::TurnStarted(started) => Some(started),
            _ => None,
        })
        .collect()
}

#[test]
fn a_prompt_carrying_traceparent_in_meta_continues_the_clients_trace() {
    let telemetry = Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());
    let (mut state, sink, backend) =
        connection_reporting(ProtocolVersion::V2, Arc::new(Answers), Some(telemetry.clone()));

    prompt_with(
        &mut state,
        &sink,
        &backend,
        json!([{"type": "text", "text": "hello"}]),
        json!({"traceparent": CALLER_TRACEPARENT, "tracestate": "vendor=opaque"}),
    );

    let caller =
        trogonai_harness_telemetry::SpanContext::from_traceparent(CALLER_TRACEPARENT).expect("a valid traceparent");
    let started = started_turns(&telemetry);
    assert_eq!(started.len(), 1);
    assert_eq!(started[0].span.context.trace_id, caller.trace_id);
    assert_eq!(started[0].span.parent, Some(caller.span_id));
    assert_eq!(
        started[0].trace_state.as_ref().map(|state| state.as_str()),
        Some("vendor=opaque")
    );
    let records = telemetry.records();
    assert!(records.iter().any(|record| matches!(
        record,
        trogonai_harness_telemetry::TelemetryRecord::ModelCall(call)
            if call.span.context.trace_id == caller.trace_id
    )));
    assert!(records.iter().any(|record| matches!(
        record,
        trogonai_harness_telemetry::TelemetryRecord::TurnFinished(finished)
            if finished.outcome == trogonai_harness_telemetry::TurnOutcome::Completed
    )));
}

#[test]
fn the_turns_of_one_acp_session_link_each_to_the_one_before() {
    let telemetry = Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());
    let (mut state, sink, backend) =
        connection_reporting(ProtocolVersion::V2, Arc::new(Answers), Some(telemetry.clone()));

    for text in ["one", "two"] {
        prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": text}]));
    }

    let started = started_turns(&telemetry);
    assert_eq!(started.len(), 2);
    assert_eq!(started[0].previous_turn, None);
    assert_eq!(started[1].previous_turn, Some(started[0].span.context));
    assert_ne!(
        started[1].span.context.trace_id, started[0].span.context.trace_id,
        "each turn is its own trace"
    );
    assert!(
        started.iter().all(|turn| turn.scope.session.is_some()),
        "every turn names its session"
    );
}

#[test]
fn a_host_without_a_sink_reports_nothing_for_a_prompt_with_traceparent() {
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, Arc::new(Answers));

    let frames = prompt_with(
        &mut state,
        &sink,
        &backend,
        json!([{"type": "text", "text": "hello"}]),
        json!({"traceparent": CALLER_TRACEPARENT}),
    );

    assert_eq!(answers_to_prompt(&frames).len(), 1, "{frames:#?}");
}

#[test]
fn a_compact_reports_its_summary_request_as_a_trace_of_its_own() {
    let telemetry = Arc::new(trogonai_harness_telemetry::CapturingTelemetrySink::new());
    let (mut state, sink, backend) =
        connection_reporting(ProtocolVersion::V2, Arc::new(Answers), Some(telemetry.clone()));
    // Compaction needs older turns to summarise, two at least.
    for text in ["first", "second"] {
        prompt(&mut state, &sink, &backend, json!([{"type": "text", "text": text}]));
    }
    let turn_records = telemetry.drain();

    prompt(
        &mut state,
        &sink,
        &backend,
        json!([{"type": "text", "text": "/compact"}]),
    );

    let records = telemetry.records();
    let compactions: Vec<_> = records
        .iter()
        .filter_map(|record| match record {
            trogonai_harness_telemetry::TelemetryRecord::ModelCall(call) => Some(call),
            _ => None,
        })
        .collect();
    assert!(!compactions.is_empty(), "{records:#?}");
    assert!(compactions.iter().all(|call| {
        call.purpose == trogonai_harness_telemetry::ModelPurpose::Compaction
            && call.span.parent.is_none()
            && call.scope.turn.is_none()
            && call.scope.session.is_some()
    }));
    assert!(
        records
            .iter()
            .all(|record| !matches!(record, trogonai_harness_telemetry::TelemetryRecord::TurnStarted(_))),
        "a compact opens no turn"
    );
    assert!(!turn_records.is_empty());
}

/// Answers every request with one finished reply, keeping what each asked.
#[derive(Default)]
struct Recording {
    requests: std::sync::Mutex<Vec<ProviderRequest>>,
}

#[async_trait]
impl StreamProvider for Recording {
    async fn stream(&self, request: ProviderRequest) -> Result<EventStream, ProviderError> {
        self.requests.lock().expect("unpoisoned").push(request.clone());
        Answers.stream(request).await
    }

    async fn models(&self) -> Result<Vec<ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

#[test]
fn a_new_prompt_keeps_the_turn_a_crash_left_behind_and_the_call_it_was_running() {
    let provider = Arc::new(Recording::default());
    let (mut state, sink, backend) = connection(ProtocolVersion::V2, provider.clone());
    let call_id = ToolCallId::new("call-crashed").expect("a call id");
    let trogonai_harness_session::event_log::Event::RecoveryCheckpointSet(mut crashed) =
        crashed_turn("what was interrupted")
    else {
        unreachable!("crashed_turn sets a checkpoint")
    };
    crashed.checkpoint.execution.tool_steps.push(
        ToolExecutionStep::new(
            vec![ToolCall::local(
                call_id.clone(),
                ToolName::new("shell").expect("a tool name"),
                "{}".to_owned(),
            )],
            vec![PersistedToolResult::new(
                call_id.clone(),
                ToolName::new("shell").expect("a tool name"),
                PersistedToolStatus::Failure,
                trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT,
            )],
        )
        .said("Running it."),
    );
    commit_on_active_log(
        &state,
        trogonai_harness_session::event_log::Event::RecoveryCheckpointSet(crashed),
    );

    let frames = prompt(
        &mut state,
        &sink,
        &backend,
        json!([{"type": "text", "text": "are you done"}]),
    );

    assert!(answers_to_prompt(&frames)[0].get("error").is_none(), "{frames:#?}");
    let requests = provider.requests.lock().expect("unpoisoned");
    let messages = &requests.last().expect("the prompt was sent").messages;
    let users: Vec<&str> = messages
        .iter()
        .filter_map(|message| match message {
            HistoryMessage::User { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .collect();
    let interrupted = users
        .iter()
        .position(|text| *text == "what was interrupted")
        .unwrap_or_else(|| panic!("the interrupted prompt is shown: {users:#?}"));
    let next = users
        .iter()
        .position(|text| text.starts_with("are you done"))
        .unwrap_or_else(|| panic!("the new prompt is sent: {users:#?}"));
    assert!(interrupted < next, "{users:#?}");
    assert!(
        messages.iter().any(|message| matches!(
            message,
            HistoryMessage::ToolResult { tool_call_id, content, .. }
                if *tool_call_id == call_id
                    && content == trogonai_harness_session::INTERRUPTED_TOOL_OUTPUT
        )),
        "the call that was running is shown answered: {messages:#?}"
    );
    drop(requests);

    let active = state.active_session.as_ref().expect("the session is open");
    let log = block_on(active.log.lock());
    let writable = log.as_ref().expect("a writable session log");
    assert!(writable.state().recovery_checkpoint.is_none());
    let saved = block_on(
        trogonai_harness_session::conversation_storage::load_conversation_state_if_present(
            writable.store(),
            writable.active_id(),
        ),
    )
    .expect("a session that reads back")
    .expect("a session in the conversation format");
    let turns = saved.history.turns();
    assert_eq!(turns.len(), 2, "{turns:#?}");
    assert!(
        matches!(&turns[0], HistoryTurn::Interrupted(turn) if turn.user.text == "what was interrupted"),
        "{turns:#?}"
    );
}

/// [`connection`], with a journal attached to the session it opens.
fn journaled_connection(
    version: ProtocolVersion,
    provider: Arc<dyn StreamProvider>,
) -> (
    ServerState<OfflineTransport>,
    Collected,
    Rc<dyn SessionBackend<OfflineTransport>>,
) {
    journaled_connection_over(version, provider, home())
}

/// [`journaled_connection`], over the profile home the test holds on to.
fn journaled_connection_over(
    version: ProtocolVersion,
    provider: Arc<dyn StreamProvider>,
    home: ProfileHome,
) -> (
    ServerState<OfflineTransport>,
    Collected,
    Rc<dyn SessionBackend<OfflineTransport>>,
) {
    let sink = Collected::default();
    let mut host = fixture::server_host();
    host.home = Some(home);
    host.entropy = fixture::distinct_entropy();
    let store = Arc::new(trogonai_harness_host::memory::MemoryJournalStore::with_clock(
        host.clock.clone(),
    ));
    let config = fixture::launch_config()
        .with_stream_provider(provider)
        .with_allow_native_tools(true);
    let mut state = ServerState::new(config, Box::new(sink.clone()), host);
    {
        let mut connection = state.connection.borrow_mut();
        connection.initialized = true;
        connection.protocol_version = version;
        connection.workspace_root = Some(WorkspaceRoot::new("/work/project").expect("valid workspace root"));
        connection.api_key = Some(Credential::new("rust-fixture-key").expect("valid credential"));
        connection.selected_model = Some(ModelId::new("gpt-4").expect("valid model id"));
        connection.configured_model = Some(ModelId::new("gpt-4").expect("valid model id"));
    }
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend().with_journal(store));
    send(&mut state, &backend, &request(1, "session/new", json!({})));
    assert!(
        state
            .active_session
            .as_ref()
            .expect("a session is open")
            .journal
            .is_attached(),
        "the session keeps a journal"
    );
    (state, sink, backend)
}

/// How many inputs the active session's journal has recorded.
fn journaled_inputs(state: &ServerState<OfflineTransport>) -> usize {
    let journal = &state.active_session.as_ref().expect("a session is open").journal;
    block_on(journal.state()).expect("the journal is open").inputs().len()
}

fn oversized_image() -> Value {
    let bytes = vec![0_u8; trogonai_harness_images::badge::MAX_IMAGE_BYTES + 1];
    json!({"type": "image", "data": trogonai_harness_text::base64::encode(&bytes), "mimeType": "image/png"})
}

#[test]
fn a_refused_prompt_on_a_journaled_session_leaves_no_input_and_no_operation() {
    let refusals = [
        (ProtocolVersion::V1, "no block", json!([])),
        (ProtocolVersion::V2, "no block", json!([])),
        (
            ProtocolVersion::V1,
            "only whitespace",
            json!([{"type": "text", "text": "  \n "}]),
        ),
        (
            ProtocolVersion::V2,
            "only whitespace",
            json!([{"type": "text", "text": "  "}]),
        ),
        (
            ProtocolVersion::V1,
            "an image that is not base64",
            json!([{"type": "image", "data": "not-base64", "mimeType": "image/png"}]),
        ),
        (
            ProtocolVersion::V2,
            "an image with no data",
            json!([{"type": "image", "data": "", "mimeType": "image/png"}]),
        ),
        (ProtocolVersion::V1, "an oversized image", json!([oversized_image()])),
        (
            ProtocolVersion::V2,
            "a block the agent did not advertise",
            json!([{"type": "audio", "data": "AAAA", "mimeType": "audio/wav"}]),
        ),
    ];
    for (version, what, blocks) in refusals {
        let provider = Arc::new(CountsRequests::default());
        let (mut state, sink, backend) = journaled_connection(version, provider.clone());
        let meta = json!({"trogonai": {"operationId": "op-1"}});

        let frames = prompt_with(&mut state, &sink, &backend, blocks, meta.clone());

        let answers = answers_to_prompt(&frames);
        assert_eq!(answers.len(), 1, "{version:?} {what}: {frames:#?}");
        assert_eq!(
            answers[0]["error"]["code"],
            error_code::INVALID_PARAMS,
            "{version:?} {what}: {frames:#?}"
        );
        assert_eq!(journaled_inputs(&state), 0, "{version:?} {what}: nothing was journaled");
        assert_eq!(provider.requests.load(Ordering::SeqCst), 0, "{version:?} {what}");

        // Had the refusal admitted the operation, a different prompt under
        // the same id would be told the id was already used.
        let frames = prompt_with(
            &mut state,
            &sink,
            &backend,
            json!([{"type": "text", "text": "hello"}]),
            meta,
        );
        let answers = answers_to_prompt(&frames);
        assert!(answers[0]["error"].is_null(), "{version:?} {what}: {frames:#?}");
        assert_eq!(
            journaled_inputs(&state),
            1,
            "{version:?} {what}: the next prompt is journaled"
        );
        assert_eq!(provider.requests.load(Ordering::SeqCst), 1, "{version:?} {what}");
    }
}

#[test]
fn an_image_a_journaled_session_cannot_snapshot_is_refused_before_it_is_journaled_or_admitted() {
    let provider = Arc::new(CountsRequests::default());
    let (mut state, sink, backend) = journaled_connection(ProtocolVersion::V1, provider.clone());
    let meta = json!({"trogonai": {"operationId": "op-1"}});
    let read_only = trogonai_harness_session::store::SessionStore::new(
        trogonai_harness_session::root::SessionsRoot::over(
            trogonai_harness_host::private_state::PrivateStore::new(
                trogonai_harness_host::private_state::memory::MemoryPrivateDir::with_mode(
                    trogonai_harness_host::Mode::PRIVATE_DIR,
                ),
            ),
            "/profile/sessions",
            trogonai_harness_session::log_markers::OpenMode::ReadOnly,
        ),
        trogonai_harness_session::WorkspaceRoot::new("/work/project").expect("a session workspace root"),
        Arc::new(Settings),
    );
    let session = state.active_session.as_mut().expect("a session is open");
    let writable = session.store.replace(Rc::new(read_only));

    let frames = prompt_with(
        &mut state,
        &sink,
        &backend,
        json!([{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}]),
        meta.clone(),
    );

    let answers = answers_to_prompt(&frames);
    assert_eq!(answers.len(), 1, "{frames:#?}");
    assert_eq!(answers[0]["error"]["code"], error_code::INVALID_PARAMS, "{frames:#?}");
    assert_eq!(
        answers[0]["error"]["message"],
        "Image prompt blocks are not supported in this runtime"
    );
    assert_eq!(journaled_inputs(&state), 0, "nothing was journaled");
    assert_eq!(provider.requests.load(Ordering::SeqCst), 0);

    state.active_session.as_mut().expect("a session is open").store = writable;
    let frames = prompt_with(
        &mut state,
        &sink,
        &backend,
        json!([{"type": "text", "text": "hello"}]),
        meta,
    );
    assert!(answers_to_prompt(&frames)[0]["error"].is_null(), "{frames:#?}");
    assert_eq!(journaled_inputs(&state), 1);
}

#[test]
fn an_image_whose_snapshot_cannot_be_written_is_refused_before_it_is_journaled_and_a_retry_runs() {
    // The retry is sent under the refused request's own id, then under a new one.
    for (version, retry_id) in [
        (ProtocolVersion::V1, 9),
        (ProtocolVersion::V1, 10),
        (ProtocolVersion::V2, 9),
        (ProtocolVersion::V2, 10),
    ] {
        let provider = Arc::new(CountsRequests::default());
        let dir = empty_home_dir();
        let (mut state, sink, backend) = journaled_connection_over(version, provider.clone(), home_over(dir.clone()));
        let meta = json!({"trogonai": {"operationId": "op-1"}});
        let image = json!([{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}]);

        // The directory can be opened, so only the write itself fails.
        dir.faults().fail_file_sync();
        let frames = prompt_with(&mut state, &sink, &backend, image.clone(), meta.clone());

        let answers = answers_to_prompt(&frames);
        assert_eq!(answers.len(), 1, "{version:?}: {frames:#?}");
        assert_eq!(
            answers[0]["error"]["code"],
            error_code::INVALID_PARAMS,
            "{version:?}: {frames:#?}"
        );
        assert_eq!(
            journaled_inputs(&state),
            0,
            "{version:?}: the refused prompt was never journaled, so nothing is pending or withdrawn"
        );
        assert_eq!(provider.requests.load(Ordering::SeqCst), 0, "{version:?}");

        // Had the refusal kept the operation claimed, the retry would be told
        // the operation is active; had it journaled the input, a retry under
        // the same request id would be refused by the journal.
        dir.faults().heal();
        let frames = prompt_with_id(&mut state, &sink, &backend, retry_id, image, meta);
        let retried: Vec<_> = frames.iter().filter(|frame| frame["id"] == retry_id).collect();
        assert_eq!(retried.len(), 1, "{version:?} id {retry_id}: {frames:#?}");
        assert!(retried[0]["error"].is_null(), "{version:?} id {retry_id}: {frames:#?}");
        assert_eq!(journaled_inputs(&state), 1, "{version:?} id {retry_id}");
        assert_eq!(provider.requests.load(Ordering::SeqCst), 1, "{version:?} id {retry_id}");
    }
}

/// The names of every file under `dir`, by path, in order.
fn files_under(dir: &trogonai_harness_host::private_state::memory::MemoryPrivateDir) -> Vec<String> {
    let mut found = Vec::new();
    for name in dir.names() {
        match dir.dir(&name) {
            Some(child) => found.extend(files_under(&child).into_iter().map(|path| format!("{name}/{path}"))),
            None => found.push(name),
        }
    }
    found
}

#[test]
fn a_terminal_retry_of_an_image_prompt_writes_no_snapshot() {
    for version in [ProtocolVersion::V1, ProtocolVersion::V2] {
        let provider = Arc::new(CountsRequests::default());
        let dir = empty_home_dir();
        let (mut state, sink, backend) = journaled_connection_over(version, provider.clone(), home_over(dir.clone()));
        let image = json!([{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}]);
        // Version 1 names an operation in `_meta`; version 2 sends a key.
        let send_prompt = |state: &mut ServerState<OfflineTransport>| {
            let session = session_id(state);
            let mut params = json!({"sessionId": session, "prompt": image});
            match version {
                ProtocolVersion::V1 => params["_meta"] = json!({"trogonai": {"operationId": "op-1"}}),
                ProtocolVersion::V2 => params["idempotencyKey"] = json!("op-1"),
            }
            let before = sink.frames().len();
            send(state, &backend, &request(9, "session/prompt", params));
            block_on(state.reap_active_prompt()).expect("the turn's end reaches the client");
            frames_from(&sink, before)
        };

        let first = send_prompt(&mut state);
        assert!(
            answers_to_prompt(&first)[0]["error"].is_null(),
            "{version:?}: {first:#?}"
        );
        let after_first = files_under(&dir);
        assert!(
            after_first.iter().any(|path| path.contains("image-")),
            "{version:?}: the first attempt keeps its snapshot: {after_first:?}"
        );

        let retry = send_prompt(&mut state);

        assert!(
            answers_to_prompt(&retry)[0]["error"].is_null(),
            "{version:?}: {retry:#?}"
        );
        assert_eq!(
            provider.requests.load(Ordering::SeqCst),
            1,
            "{version:?}: no second turn"
        );
        assert_eq!(
            files_under(&dir),
            after_first,
            "{version:?}: answering the retry neither wrote nor deleted a snapshot"
        );
    }
}
