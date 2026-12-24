use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use futures_util::stream;
use trogonai_harness_contracts::provider::{EventStream, ProviderError, ProviderRequest, StreamEvent, StreamProvider};
use trogonai_harness_types::{FinishReason, ProviderCompletion, ToolCall, ToolCallId, ToolName};

use super::*;
use crate::prompt::handle_prompt::AcpPromptHandler;
use crate::prompt_seam::{PromptHandler, PromptRequest};

pub(super) struct Scripted {
    generations: Mutex<VecDeque<Option<ToolCall>>>,
}

#[async_trait]
impl StreamProvider for Scripted {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        let tool_call = self
            .generations
            .lock()
            .expect("script not poisoned")
            .pop_front()
            .expect("no more generations than scripted");
        let completion = ProviderCompletion {
            content: tool_call.is_none().then(|| "done".to_owned()),
            finish_reason: Some(if tool_call.is_some() {
                FinishReason::ToolCalls
            } else {
                FinishReason::Stop
            }),
            tool_calls: tool_call.into_iter().collect(),
            ..ProviderCompletion::default()
        };
        Ok(Box::pin(stream::iter([Ok(StreamEvent::Finished(Box::new(
            completion,
        )))])))
    }

    async fn models(&self) -> Result<Vec<trogonai_harness_types::ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

pub(super) fn scripted() -> Arc<Scripted> {
    scripted_turns(1)
}

/// A provider that searches once and then stops, `turns` times over.
pub(super) fn scripted_turns(turns: usize) -> Arc<Scripted> {
    let search = ToolCall::local(
        ToolCallId::new("search-one").expect("valid tool call id"),
        ToolName::new("capability_search").expect("valid tool name"),
        json!({"query": "file search"}).to_string(),
    );
    Arc::new(Scripted {
        generations: Mutex::new(std::iter::repeat_n([Some(search), None], turns).flatten().collect()),
    })
}

struct Refusing;

#[async_trait]
impl StreamProvider for Refusing {
    async fn stream(&self, _request: ProviderRequest) -> Result<EventStream, ProviderError> {
        Err(ProviderError::BadRequest("no".to_owned()))
    }

    async fn models(&self) -> Result<Vec<trogonai_harness_types::ModelId>, ProviderError> {
        Ok(Vec::new())
    }
}

pub(super) fn state(sink: Collected) -> ServerState<OfflineTransport> {
    state_serving(sink, scripted())
}

fn state_serving(sink: Collected, provider: Arc<dyn StreamProvider>) -> ServerState<OfflineTransport> {
    state_on(sink, provider, fixture::server_host())
}

pub(super) fn state_on(
    sink: Collected,
    provider: Arc<dyn StreamProvider>,
    mut host: ServerHost,
) -> ServerState<OfflineTransport> {
    host.home = Some(home());
    let config = fixture::launch_config()
        .with_stream_provider(provider)
        .with_allow_native_tools(true);
    let state = ServerState::new(config, Box::new(sink), host);
    {
        let mut connection = state.connection.borrow_mut();
        connection.initialized = true;
        connection.workspace_root = Some(WorkspaceRoot::new("/work/project").expect("valid workspace root"));
        connection.api_key = Some(Credential::new("rust-fixture-key").expect("valid credential"));
        connection.selected_model = Some(ModelId::new("gpt-4").expect("valid model id"));
        connection.configured_model = Some(ModelId::new("gpt-4").expect("valid model id"));
    }
    state
}

pub(super) fn new_session(
    state: &mut ServerState<OfflineTransport>,
    backend: &Rc<dyn SessionBackend<OfflineTransport>>,
    id: i64,
    params: Value,
) {
    session_request(state, backend, id, "session/new", params);
}

pub(super) fn session_request(
    state: &mut ServerState<OfflineTransport>,
    backend: &Rc<dyn SessionBackend<OfflineTransport>>,
    id: i64,
    method: &str,
    params: Value,
) {
    let handler: Rc<dyn PromptHandler<OfflineTransport>> = Rc::new(AcpPromptHandler);
    block_on(crate::server::dispatch(
        state,
        &request(id, method, params),
        backend,
        &handler,
    ))
    .expect("the answer reaches the client");
}

pub(super) fn run_prompt(state: &ServerState<OfflineTransport>) {
    prompt_outcome(state);
}

/// Runs one prompt and returns how it ended.
pub(super) fn prompt_outcome(state: &ServerState<OfflineTransport>) -> crate::prompt_seam::TerminalOutcome {
    let handles = state.prompt_handles().expect("an active session");
    // `start_prompt` clears a cancel left by an earlier interrupt or reattach.
    handles
        .session
        .cancel_flag
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let request = crate::prompt::test_support::read_input(
        &handles,
        PromptRequest {
            input: Default::default(),
            id: Some(RequestId::Integer(9)),
            params: Some(json!({
                "sessionId": handles.session.session_id.as_str(),
                "prompt": [{"type": "text", "text": "Search and summarize."}]
            })),
            mode: handles.session.settings().mode.clone(),
            permission_mode: trogonai_harness_contracts::PermissionMode::Auto,
        },
    );
    block_on(AcpPromptHandler.handle_prompt(handles, request)).expect("prompt completes")
}

fn hooks(sink: &Collected) -> Vec<Value> {
    frames_named(sink, crate::wire::HOOK_METHOD)
        .map(|frame| frame["params"].clone())
        .collect()
}

fn frames_named<'a>(sink: &Collected, method: &'a str) -> impl Iterator<Item = Value> + 'a {
    sink.frames()
        .into_iter()
        .map(|frame| serde_json::from_str::<Value>(&frame).expect("a JSON frame"))
        .filter(move |frame| frame["method"] == method)
}

fn kinds(events: &[Value]) -> Vec<&str> {
    events
        .iter()
        .map(|event| event["type"].as_str().expect("an event type"))
        .collect()
}

#[test]
fn either_revision_receives_hooks_under_the_extension_name() {
    for version in [crate::wire::ProtocolVersion::V1, crate::wire::ProtocolVersion::V2] {
        let sink = Collected::default();
        let mut state = state(sink.clone());
        state.connection.borrow_mut().protocol_version = version;
        let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
        new_session(&mut state, &backend, 1, json!({"_meta": {"trogonai": {"hooks": {}}}}));

        run_prompt(&state);

        assert!(!hooks(&sink).is_empty(), "no hook was sent on {version:?}");
        assert_eq!(
            frames_named(&sink, "libtrogonai/hook").count(),
            0,
            "a hook went out under the bare name on {version:?}"
        );
    }
}

#[test]
fn a_host_that_opts_in_receives_versioned_content_free_hooks_for_the_turn() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    let params = json!({"_meta": {"trogonai": {"hooks": {}}}});
    new_session(&mut state, &backend, 1, params);
    assert_eq!(
        response_with_id(&sink, 1)["result"]["_meta"]["trogonai"]["hooks"]["version"],
        1
    );

    run_prompt(&state);

    let events = hooks(&sink);
    let kinds = kinds(&events);
    assert!(kinds.contains(&"tool.start"), "{kinds:?}");
    assert!(kinds.contains(&"tool.end"), "{kinds:?}");
    assert_eq!(kinds.last(), Some(&"turn.end"), "{kinds:?}");
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"].clone();
    for event in &events {
        assert_eq!(event["version"], 1);
        assert_eq!(event["sessionId"], session_id);
        assert!(event.get("argumentsJson").is_none());
        assert!(event.get("result").is_none());
    }
    let tool_start = events
        .iter()
        .find(|event| event["type"] == "tool.start")
        .expect("a tool.start");
    assert_eq!(tool_start["callId"], "search-one");
    assert_eq!(tool_start["name"], "capability_search");
}

#[test]
fn capture_content_adds_bounded_tool_content() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    let params = json!({"_meta": {"trogonai": {"hooks": {"captureContent": true}}}});
    new_session(&mut state, &backend, 1, params);

    run_prompt(&state);

    let events = hooks(&sink);
    let tool_start = events
        .iter()
        .find(|event| event["type"] == "tool.start")
        .expect("a tool.start");
    assert!(tool_start["argumentsJson"].as_str().is_some());
}

#[test]
fn a_host_that_does_not_opt_in_receives_no_hooks() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(&mut state, &backend, 1, json!({}));
    assert!(response_with_id(&sink, 1)["result"]["_meta"]["trogonai"]["hooks"].is_null());

    run_prompt(&state);

    assert!(hooks(&sink).is_empty());
}

#[test]
fn reloading_the_active_session_without_hooks_turns_them_off() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(&mut state, &backend, 1, json!({"_meta": {"trogonai": {"hooks": {}}}}));
    let session_id = response_with_id(&sink, 1)["result"]["sessionId"].clone();

    session_request(
        &mut state,
        &backend,
        2,
        "session/load",
        json!({"sessionId": session_id}),
    );

    assert!(response_with_id(&sink, 2)["result"]["modes"].is_object());
    assert!(response_with_id(&sink, 2)["result"]["_meta"]["trogonai"]["hooks"].is_null());
    run_prompt(&state);
    assert!(hooks(&sink).is_empty());
}

#[test]
fn malformed_hooks_options_are_rejected_before_a_session_exists() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    let params = json!({"_meta": {"trogonai": {"hooks": {"captureContent": "yes"}}}});
    new_session(&mut state, &backend, 1, params);
    assert_eq!(response_with_id(&sink, 1)["error"]["code"], error_code::INVALID_PARAMS);
    assert!(state.active_session.is_none());
}

fn of_kind<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
    events.iter().filter(|event| event["type"] == kind).collect()
}

#[test]
fn every_model_call_has_one_start_and_one_terminal_event_that_names_its_tool_calls() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(&mut state, &backend, 1, json!({"_meta": {"trogonai": {"hooks": {}}}}));

    run_prompt(&state);

    let events = hooks(&sink);
    let starts = of_kind(&events, "model.start");
    let ends = of_kind(&events, "model.end");
    assert_eq!(starts.len(), 2, "{:?}", kinds(&events));
    assert_eq!(ends.len(), 2, "{:?}", kinds(&events));
    assert_ne!(starts[0]["modelId"], starts[1]["modelId"]);
    for (start, end) in starts.iter().zip(&ends) {
        assert_eq!(start["modelId"], end["modelId"]);
        assert_eq!(start["purpose"], "agent");
        assert_eq!(end["outcome"], "completed");
    }
    assert_eq!(ends[0]["toolCallIds"], json!(["search-one"]));
    assert_eq!(ends[1]["toolCallIds"], json!([]));
    assert!(events.iter().all(|event| event.get("messages").is_none()));
}

#[test]
fn a_refused_model_call_ends_exactly_once_as_failed() {
    let sink = Collected::default();
    let mut state = state_serving(sink.clone(), Arc::new(Refusing));
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(&mut state, &backend, 1, json!({"_meta": {"trogonai": {"hooks": {}}}}));

    run_prompt(&state);

    let events = hooks(&sink);
    let starts = of_kind(&events, "model.start");
    let ends = of_kind(&events, "model.end");
    assert_eq!(starts.len(), 1, "{:?}", kinds(&events));
    assert_eq!(ends.len(), 1, "{:?}", kinds(&events));
    assert_eq!(ends[0]["modelId"], starts[0]["modelId"]);
    assert_eq!(ends[0]["outcome"], "failed");
}

#[test]
fn a_tool_result_is_reported_after_execution_ends_and_before_the_next_model_call() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    let params = json!({"_meta": {"trogonai": {"hooks": {"captureContent": true}}}});
    new_session(&mut state, &backend, 1, params);

    run_prompt(&state);

    let events = hooks(&sink);
    let kinds = kinds(&events);
    let position = |kind: &str| kinds.iter().position(|candidate| *candidate == kind);
    let end = position("tool.end").expect("a tool.end");
    let result = position("tool.result").expect("a tool.result");
    assert!(end < result, "{kinds:?}");
    let next_model = kinds
        .iter()
        .enumerate()
        .filter(|(_, kind)| **kind == "model.start")
        .map(|(index, _)| index)
        .nth(1)
        .expect("a second model call");
    assert!(result < next_model, "{kinds:?}");
    let event = of_kind(&events, "tool.result")[0];
    assert_eq!(event["callId"], "search-one");
    let ended = of_kind(&events, "tool.end")[0];
    assert_eq!(ended["outcome"], "failed");
    assert_eq!(event["status"], "failure");
    assert_eq!(event["result"], ended["result"]);
}

#[test]
fn tool_result_content_is_withheld_unless_requested() {
    let sink = Collected::default();
    let mut state = state(sink.clone());
    let backend: Rc<dyn SessionBackend<OfflineTransport>> = Rc::new(backend());
    new_session(&mut state, &backend, 1, json!({"_meta": {"trogonai": {"hooks": {}}}}));

    run_prompt(&state);

    let events = hooks(&sink);
    let result = of_kind(&events, "tool.result");
    assert_eq!(result.len(), 1, "{:?}", kinds(&events));
    assert!(result[0].get("result").is_none());
}
