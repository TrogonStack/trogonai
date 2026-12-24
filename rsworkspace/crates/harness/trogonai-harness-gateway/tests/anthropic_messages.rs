#![allow(clippy::expect_used, clippy::panic)]
//! The Anthropic Messages protocol, driven through a configured provider the
//! way a turn drives it: real encoder, real stream reducer, scripted HTTP.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Value, json};
use trogonai_harness_contracts::provider::{
    ProviderError, ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice, VerifiedImages,
};
use trogonai_harness_contracts::tool::{ToolRisk, ToolSpec};
use trogonai_harness_gateway::{
    AnthropicMessagesOptions, AnthropicVersion, CacheTtl, ConfiguredAuth, ConfiguredModelMetadata, ConfiguredProtocol,
    ConfiguredProviderSpec, ConfiguredStreamProvider, ConfiguredStreamTiming, RefusalFallback, ThinkingBinding,
    ThinkingMode, bundle, project_configured_replay,
};
use trogonai_harness_host::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::completion::{ProviderCompletion, ProviderFailureCause};
use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::turn::FinishReason;
use trogonai_harness_types::{Credential, Message, ModelId, ToolCall, ToolCallId, ToolName, ToolStatus};

const MODEL: &str = "claude-opus-5-5";
const KEY: &str = "\x73k-ant-rust-fixture-key";

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

/// Answers each request with the next scripted reply and keeps what was sent.
#[derive(Clone, Default)]
struct Script {
    replies: Arc<Mutex<Vec<(u16, String, usize)>>>,
    sent: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Script {
    fn answering(self, status: u16, body: impl Into<String>) -> Self {
        self.chunked(status, body, usize::MAX)
    }

    fn chunked(self, status: u16, body: impl Into<String>, chunk: usize) -> Self {
        self.replies.lock().expect("replies").push((status, body.into(), chunk));
        self
    }

    fn sent(&self) -> Vec<HttpRequest> {
        self.sent.lock().expect("sent").clone()
    }

    fn bodies(&self) -> Vec<Value> {
        self.sent()
            .iter()
            .map(|request| serde_json::from_slice(request.body.as_deref().expect("a body")).expect("json"))
            .collect()
    }
}

#[async_trait]
impl HttpTransport for Script {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.sent.lock().expect("sent").push(request);
        let (status, body, chunk) = self.replies.lock().expect("replies").remove(0);
        let chunks: Vec<Result<Bytes, HttpError>> = body
            .as_bytes()
            .chunks(chunk.min(body.len().max(1)))
            .map(|piece| Ok(Bytes::copy_from_slice(piece)))
            .collect();
        Ok(HttpResponse {
            status,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

fn spec() -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: "claude".to_owned(),
        base_url: "https://api.anthropic.com/v1".to_owned(),
        auth: ConfiguredAuth::ApiKeyHeader,
        protocol: ConfiguredProtocol::AnthropicMessages(AnthropicMessagesOptions::default()),
        reviewer_model: None,
        binding_identity: [7; 32],
        model_metadata: vec![ConfiguredModelMetadata {
            id: MODEL.to_owned(),
            supports_vision: Some(true),
            ..Default::default()
        }],
    }
}

fn read_tool() -> ToolSpec {
    ToolSpec {
        name: ToolName::new("read_file").expect("tool"),
        description: "Read a file".to_owned(),
        input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        risk: ToolRisk::ReadOnly,
        permission_target: Default::default(),
        permission_category: None,
    }
}

fn request(messages: Vec<Message>) -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new(MODEL).expect("model"),
        messages,
        tools: vec![read_tool()],
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

fn opening() -> Vec<Message> {
    vec![
        Message::system("You are a careful engineer."),
        Message::user("Read the config."),
    ]
}

fn provider(spec: &ConfiguredProviderSpec, script: &Script) -> ConfiguredStreamProvider<Script> {
    ConfiguredStreamProvider::new(
        bundle(spec),
        script.clone(),
        Some(Credential::new(KEY).expect("credential")),
        ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer)),
    )
}

struct Turn {
    events: Vec<StreamEvent>,
    outcome: Result<ProviderCompletion, ProviderError>,
}

fn run(spec: &ConfiguredProviderSpec, script: &Script, request: ProviderRequest) -> Turn {
    let provider = provider(spec, script);
    futures_executor::block_on(async move {
        let mut stream = match provider.stream(request).await {
            Ok(stream) => stream,
            Err(error) => {
                return Turn {
                    events: Vec::new(),
                    outcome: Err(error),
                };
            }
        };
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            match event {
                Ok(StreamEvent::Finished(completion)) => {
                    return Turn {
                        events,
                        outcome: Ok(*completion),
                    };
                }
                Ok(event) => events.push(event),
                Err(error) => {
                    return Turn {
                        events,
                        outcome: Err(error),
                    };
                }
            }
        }
        panic!("the stream ended without settling");
    })
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().expect("type")))
        .collect()
}

fn message_start() -> Value {
    json!({"type": "message_start", "message": {"id": "msg_01", "model": MODEL, "content": [],
        "usage": {"input_tokens": 10, "cache_creation_input_tokens": 200,
                  "cache_read_input_tokens": 3000, "output_tokens": 1}}})
}

fn stop(reason: &str) -> [Value; 2] {
    [
        json!({"type": "message_delta", "delta": {"stop_reason": reason},
               "usage": {"output_tokens": 42}}),
        json!({"type": "message_stop"}),
    ]
}

/// Thinking, then text, then one tool call: what a tool turn looks like.
fn tool_turn_wire() -> String {
    let mut events = vec![
        message_start(),
        json!({"type": "ping"}),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "thinking_delta", "thinking": "The config is "}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "thinking_delta", "thinking": "in the root."}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "signature_delta", "signature": "sig-abc"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 1,
               "delta": {"type": "text_delta", "text": "Reading it now."}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "a_future_event", "payload": true}),
        json!({"type": "content_block_start", "index": 2,
               "content_block": {"type": "tool_use", "id": "toolu_01", "name": "read_file",
                                 "input": {}}}),
        json!({"type": "content_block_delta", "index": 2,
               "delta": {"type": "input_json_delta", "partial_json": "{\"path\":"}}),
        json!({"type": "content_block_delta", "index": 2,
               "delta": {"type": "input_json_delta", "partial_json": "\"app.toml\"}"}}),
        json!({"type": "content_block_stop", "index": 2}),
    ];
    events.extend(stop("tool_use"));
    sse(&events)
}

fn text_turn_wire(text: &str) -> String {
    let mut events = vec![
        message_start(),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "text_delta", "text": text}}),
        json!({"type": "content_block_stop", "index": 0}),
    ];
    events.extend(stop("end_turn"));
    sse(&events)
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request.headers.get(name).map(String::as_str)
}

/// The assistant turn and its tool result, as the turn loop would store them.
fn after_tool_turn(spec: &ConfiguredProviderSpec, completion: &ProviderCompletion) -> Vec<Message> {
    let mut messages = opening();
    messages.push(Message::Assistant {
        content: completion.content.clone(),
        tool_calls: completion.tool_calls.clone(),
        provider_replay: completion.provider_state_json.clone().map(|parts_json| ProviderReplay {
            source: ProviderSelection {
                provider: bundle(spec).provider_id(),
                model: ModelId::new(MODEL).expect("model"),
            },
            parts_json,
        }),
        standalone_response: false,
    });
    messages.push(Message::tool_result(
        ToolCallId::new("toolu_01").expect("id"),
        ToolName::new("read_file").expect("tool"),
        "debug = true",
        ToolStatus::Success,
    ));
    messages
}

#[test]
fn a_tool_turn_streams_reasoning_text_and_the_call_then_settles_with_all_three() {
    for chunk in [1, 7, 4096] {
        let script = Script::default().chunked(200, tool_turn_wire(), chunk);
        let turn = run(&spec(), &script, request(opening()));
        let completion = turn.outcome.expect("the turn settles");

        assert_eq!(
            turn.events,
            [
                StreamEvent::Reasoning("The config is ".to_owned()),
                StreamEvent::Reasoning("in the root.".to_owned()),
                StreamEvent::Content("Reading it now.".to_owned()),
                StreamEvent::ToolCallStarted {
                    id: ToolCallId::new("toolu_01").expect("id"),
                    name: ToolName::new("read_file").expect("tool"),
                },
                StreamEvent::ToolArguments {
                    id: ToolCallId::new("toolu_01").expect("id"),
                    chunk: "{\"path\":".to_owned(),
                },
                StreamEvent::ToolArguments {
                    id: ToolCallId::new("toolu_01").expect("id"),
                    chunk: "\"app.toml\"}".to_owned(),
                },
            ],
            "chunk size {chunk}"
        );
        assert_eq!(completion.content.as_deref(), Some("Reading it now."));
        assert_eq!(completion.finish_reason, Some(FinishReason::ToolCalls));
        assert_eq!(completion.tool_calls.len(), 1);
        assert_eq!(completion.tool_calls[0].arguments_json, r#"{"path":"app.toml"}"#);
        // The wire counts cached tokens apart; the runtime's input is the whole prompt.
        assert_eq!(completion.usage.input_tokens, Some(3210));
        assert_eq!(completion.usage.cache_read_tokens, Some(3000));
        assert_eq!(completion.usage.cache_write_tokens, Some(200));
        assert_eq!(completion.usage.output_tokens, Some(42));
    }
}

#[test]
fn a_request_carries_the_key_the_version_and_the_binding_beta() {
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, request(opening())).outcome.expect("settles");

    let sent = script.sent();
    assert_eq!(sent[0].url, "https://api.anthropic.com/v1/messages");
    assert_eq!(header(&sent[0], "x-api-key"), Some(KEY));
    assert_eq!(header(&sent[0], "authorization"), None);
    assert_eq!(header(&sent[0], "anthropic-version"), Some("2026-10-21"));
    assert_eq!(
        header(&sent[0], "anthropic-beta"),
        Some("thinking-binding-controls-2026-08-01")
    );
    let body = &script.bodies()[0];
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["stream"], true);
    assert_eq!(body["max_tokens"], 64_000);
    assert_eq!(
        body["thinking"],
        json!({"type": "adaptive", "display": "summarized",
               "block_binding": {"prefix_mismatch_behavior": "drop_block"}})
    );
    assert_eq!(
        body["system"],
        json!([{"type": "text", "text": "You are a careful engineer."}])
    );
    assert_eq!(
        body["messages"],
        json!([{"role": "user", "content": [{"type": "text", "text": "Read the config."}]}])
    );
    assert_eq!(body["tools"][0]["name"], "read_file");
    assert!(body["tools"][0]["input_schema"].is_object());
    // Nothing the current API version refuses is ever sent.
    for refused in ["temperature", "top_p", "top_k", "tool_choice", "cache_control"] {
        assert!(body.get(refused).is_none(), "{refused}");
    }
}

#[test]
fn a_proxy_provider_sends_a_bearer_token_its_own_version_and_no_beta() {
    let mut spec = spec();
    spec.auth = ConfiguredAuth::Bearer;
    spec.base_url = "https://llm.example.com/anthropic/v1".to_owned();
    spec.protocol = ConfiguredProtocol::AnthropicMessages(AnthropicMessagesOptions {
        version: AnthropicVersion::new("2023-06-01").expect("version"),
        thinking_binding: ThinkingBinding::Unmanaged,
        ..AnthropicMessagesOptions::default()
    });
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec, &script, request(opening())).outcome.expect("settles");

    let sent = script.sent();
    assert_eq!(sent[0].url, "https://llm.example.com/anthropic/v1/messages");
    assert_eq!(
        header(&sent[0], "authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert_eq!(header(&sent[0], "x-api-key"), None);
    assert_eq!(header(&sent[0], "anthropic-version"), Some("2023-06-01"));
    assert_eq!(header(&sent[0], "anthropic-beta"), None);
    assert_eq!(
        script.bodies()[0]["thinking"],
        json!({"type": "adaptive", "display": "summarized"})
    );
}

#[test]
fn a_model_that_predates_adaptive_thinking_is_sent_no_thinking_field() {
    let mut spec = spec();
    spec.model_metadata[0].thinking = ThinkingMode::Omitted;
    spec.model_metadata[0].max_output_tokens = Some(8192);
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec, &script, request(opening())).outcome.expect("settles");

    let body = &script.bodies()[0];
    assert!(body.get("thinking").is_none());
    assert_eq!(body["max_tokens"], 8192);
    assert_eq!(header(&script.sent()[0], "anthropic-beta"), None);
}

#[test]
fn saved_thinking_goes_back_with_its_signature_and_the_result_in_one_user_message() {
    let spec = spec();
    let script = Script::default()
        .answering(200, tool_turn_wire())
        .answering(200, text_turn_wire("debug is on"));
    let first = run(&spec, &script, request(opening())).outcome.expect("first turn");
    let mut history = after_tool_turn(&spec, &first);
    history.push(Message::user("and then summarise it"));
    run(&spec, &script, request(history)).outcome.expect("second turn");

    let body = &script.bodies()[1];
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": [{"type": "text", "text": "Read the config."}]},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "The config is in the root.",
                 "signature": "sig-abc"},
                {"type": "text", "text": "Reading it now."},
                {"type": "tool_use", "id": "toolu_01", "name": "read_file",
                 "input": {"path": "app.toml"}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "toolu_01", "content": "debug = true"},
                {"type": "text", "text": "and then summarise it"},
            ]},
        ])
    );
}

/// A tool turn from a model that writes its note before a call as a
/// progress-update `thinking` block rather than text (Claude Opus 5.5, Claude
/// Fable 5.1): a reasoning block left empty, then the note in a block of its
/// own with its own signature, then the call, and no text block at all.
fn progress_update_turn_wire() -> String {
    let mut events = vec![
        message_start(),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "signature_delta", "signature": "sig-reasoning"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1,
               "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 1,
               "delta": {"type": "thinking_delta", "thinking": "The config is in the root; reading it next."}}),
        json!({"type": "content_block_delta", "index": 1,
               "delta": {"type": "signature_delta", "signature": "sig-update"}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "content_block_start", "index": 2,
               "content_block": {"type": "tool_use", "id": "toolu_01", "name": "read_file",
                                 "input": {}}}),
        json!({"type": "content_block_delta", "index": 2,
               "delta": {"type": "input_json_delta", "partial_json": "{\"path\":\"app.toml\"}"}}),
        json!({"type": "content_block_stop", "index": 2}),
    ];
    events.extend(stop("tool_use"));
    sse(&events)
}

#[test]
fn a_progress_update_written_as_thinking_streams_as_reasoning_and_goes_back_unchanged() {
    let spec = spec();
    let script = Script::default()
        .answering(200, progress_update_turn_wire())
        .answering(200, text_turn_wire("debug is on"));
    let first = run(&spec, &script, request(opening()));
    let completion = first.outcome.expect("first turn");

    assert_eq!(
        first.events[0],
        StreamEvent::Reasoning("The config is in the root; reading it next.".to_owned()),
        "the note shows wherever reasoning shows, and the empty block shows nothing"
    );
    assert_eq!(completion.content, None, "the note is not the answer");
    assert_eq!(completion.tool_calls.len(), 1);

    let mut history = after_tool_turn(&spec, &completion);
    history.push(Message::user("and then summarise it"));
    run(&spec, &script, request(history)).outcome.expect("second turn");
    assert_eq!(
        script.bodies()[1]["messages"][1]["content"],
        json!([
            {"type": "thinking", "thinking": "", "signature": "sig-reasoning"},
            {"type": "thinking", "thinking": "The config is in the root; reading it next.",
             "signature": "sig-update"},
            {"type": "tool_use", "id": "toolu_01", "name": "read_file",
             "input": {"path": "app.toml"}},
        ])
    );
}

#[test]
fn a_refused_thinking_block_is_retried_once_with_no_thinking_at_all() {
    let spec = spec();
    let script = Script::default().answering(200, tool_turn_wire());
    let first = run(&spec, &script, request(opening())).outcome.expect("first turn");

    let refusal = json!({"type": "error", "error": {"type": "invalid_request_error",
        "message": "messages.1.content.0: Invalid `signature` in `thinking` block. The block is bound to a different conversation."}});
    let script = Script::default()
        .answering(400, refusal.to_string())
        .answering(200, text_turn_wire("debug is on"));
    let turn = run(&spec, &script, request(after_tool_turn(&spec, &first)));

    assert_eq!(
        turn.outcome.expect("the retry settles").content.as_deref(),
        Some("debug is on")
    );
    let bodies = script.bodies();
    assert_eq!(bodies.len(), 2, "exactly one retry");
    let kinds = |body: &Value| -> Vec<String> {
        body["messages"][1]["content"]
            .as_array()
            .expect("assistant blocks")
            .iter()
            .map(|block| block["type"].as_str().expect("type").to_owned())
            .collect()
    };
    assert_eq!(kinds(&bodies[0]), ["thinking", "text", "tool_use"]);
    assert_eq!(kinds(&bodies[1]), ["text", "tool_use"]);
}

#[test]
fn a_second_refusal_over_thinking_is_reported_rather_than_retried_forever() {
    let spec = spec();
    let script = Script::default().answering(200, tool_turn_wire());
    let first = run(&spec, &script, request(opening())).outcome.expect("first turn");

    let refusal = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Invalid `signature` in `thinking` block"}}"#;
    let script = Script::default().answering(400, refusal).answering(400, refusal);
    let turn = run(&spec, &script, request(after_tool_turn(&spec, &first)));

    assert!(matches!(turn.outcome, Err(ProviderError::BadRequest(_))));
    assert_eq!(script.sent().len(), 2);
}

#[test]
fn thinking_from_before_a_turn_whose_saved_blocks_are_gone_is_not_sent() {
    let spec = spec();
    let script = Script::default().answering(200, tool_turn_wire());
    let first = run(&spec, &script, request(opening())).outcome.expect("first turn");
    let mut history = after_tool_turn(&spec, &first);
    // A later turn that lost its saved blocks: sending the earlier thinking
    // would leave a gap in the run, which the API refuses.
    history.push(Message::assistant(Some("debug is on".to_owned()), Vec::new()));
    history.push(Message::user("thanks, now turn it off"));

    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec, &script, request(history)).outcome.expect("settles");

    let body = script.bodies().remove(0);
    let kinds: Vec<&str> = body["messages"][1]["content"]
        .as_array()
        .expect("assistant blocks")
        .iter()
        .map(|block| block["type"].as_str().expect("type"))
        .collect();
    assert_eq!(kinds, ["text", "tool_use"]);
}

#[test]
fn an_interrupted_thinking_block_is_never_saved_without_its_signature() {
    let mut events = vec![
        message_start(),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "thinking_delta", "thinking": "half a thought"}}),
        json!({"type": "content_block_start", "index": 1,
               "content_block": {"type": "text", "text": "cut"}}),
    ];
    events.extend(stop("max_tokens"));
    let script = Script::default().answering(200, sse(&events));
    let completion = run(&spec(), &script, request(opening()))
        .outcome
        .expect("a length stop still settles");

    assert_eq!(completion.finish_reason, Some(FinishReason::Length));
    assert_eq!(completion.content.as_deref(), Some("cut"));
    let saved = completion.provider_state_json.expect("a replay record");
    assert!(!saved.contains("half a thought"), "{saved}");
}

#[test]
fn a_call_that_streams_no_arguments_has_an_empty_object() {
    let mut events = vec![
        message_start(),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "tool_use", "id": "toolu_02", "name": "read_file",
                                 "input": {}}}),
        json!({"type": "content_block_stop", "index": 0}),
    ];
    events.extend(stop("tool_use"));
    let script = Script::default().answering(200, sse(&events));
    let completion = run(&spec(), &script, request(opening())).outcome.expect("settles");

    assert_eq!(completion.tool_calls[0].arguments_json, "{}");
}

fn falling_back_spec() -> ConfiguredProviderSpec {
    let mut spec = spec();
    spec.model_metadata[0].refusal_fallback = RefusalFallback::ServerDefault;
    spec
}

#[test]
fn only_a_model_set_to_fall_back_asks_the_api_to_answer_a_refusal_on_another_model() {
    let script = Script::default()
        .answering(200, text_turn_wire("done"))
        .answering(200, text_turn_wire("done"));
    run(&spec(), &script, request(opening())).outcome.expect("settles");
    run(&falling_back_spec(), &script, request(opening()))
        .outcome
        .expect("settles");

    let (sent, bodies) = (script.sent(), script.bodies());
    assert_eq!(
        header(&sent[0], "anthropic-beta"),
        Some("thinking-binding-controls-2026-08-01")
    );
    assert!(bodies[0].get("fallbacks").is_none());
    assert_eq!(
        header(&sent[1], "anthropic-beta"),
        Some("thinking-binding-controls-2026-08-01,server-side-fallback-2026-07-01")
    );
    assert_eq!(bodies[1]["fallbacks"], "default");
}

/// The requested model thinks, starts answering and calling a tool, then
/// declines; another model takes over and finishes with its own call.
fn taken_over_turn_wire() -> String {
    let blocks = [
        json!({"type": "thinking", "thinking": "Declined model thinking.", "signature": "sig-declined"}),
        json!({"type": "text", "text": "Reading "}),
        json!({"type": "tool_use", "id": "toolu_00", "name": "read_file", "input": {}}),
        json!({"type": "fallback", "from": {"model": MODEL}, "to": {"model": "claude-opus-5"}}),
        json!({"type": "thinking", "thinking": "Fallback thinking.", "signature": "sig-fallback"}),
        json!({"type": "text", "text": "it now."}),
        json!({"type": "tool_use", "id": "toolu_01", "name": "read_file", "input": {}}),
    ];
    let mut events = vec![message_start()];
    for (index, block) in blocks.into_iter().enumerate() {
        let call = block["type"] == "tool_use" && block["id"] == "toolu_01";
        events.push(json!({"type": "content_block_start", "index": index, "content_block": block}));
        if call {
            events.push(json!({"type": "content_block_delta", "index": index,
                               "delta": {"type": "input_json_delta", "partial_json": "{\"path\":\"app.toml\"}"}}));
        }
        events.push(json!({"type": "content_block_stop", "index": index}));
    }
    events.extend(stop("tool_use"));
    sse(&events)
}

#[test]
fn a_turn_another_model_took_over_settles_on_its_answer_and_sends_back_only_what_it_saw() {
    let spec = falling_back_spec();
    let script = Script::default()
        .answering(200, taken_over_turn_wire())
        .answering(200, text_turn_wire("debug is on"));
    let first = run(&spec, &script, request(opening()))
        .outcome
        .expect("the fallback model's answer settles the turn");

    assert_eq!(first.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(first.content.as_deref(), Some("Reading it now."));
    let calls: Vec<&str> = first.tool_calls.iter().map(|call| call.id.as_str()).collect();
    assert_eq!(calls, ["toolu_01"], "the declined model's call is never run");

    let mut history = after_tool_turn(&spec, &first);
    history.push(Message::user("and then summarise it"));
    run(&spec, &script, request(history)).outcome.expect("second turn");
    assert_eq!(
        script.bodies()[1]["messages"][1],
        json!({"role": "assistant", "content": [
            {"type": "text", "text": "Reading "},
            {"type": "fallback", "from": {"model": MODEL}, "to": {"model": "claude-opus-5"}},
            {"type": "thinking", "thinking": "Fallback thinking.", "signature": "sig-fallback"},
            {"type": "text", "text": "it now."},
            {"type": "tool_use", "id": "toolu_01", "name": "read_file", "input": {"path": "app.toml"}},
        ]})
    );
}

#[test]
fn a_taken_over_turn_is_sent_back_under_the_fallback_beta_after_the_model_stops_opting_in() {
    let script = Script::default()
        .answering(200, taken_over_turn_wire())
        .answering(200, text_turn_wire("debug is on"));
    let first = run(&falling_back_spec(), &script, request(opening()))
        .outcome
        .expect("first turn");

    let mut history = after_tool_turn(&spec(), &first);
    history.push(Message::user("and then summarise it"));
    run(&spec(), &script, request(history)).outcome.expect("second turn");

    let (sent, bodies) = (script.sent(), script.bodies());
    assert_eq!(bodies[1]["messages"][1]["content"][1]["type"], "fallback");
    assert!(bodies[1].get("fallbacks").is_none(), "no longer asks for a fallback");
    assert_eq!(
        header(&sent[1], "anthropic-beta"),
        Some("thinking-binding-controls-2026-08-01,server-side-fallback-2026-07-01")
    );
}

#[test]
fn a_refusal_settles_the_turn_and_names_its_category() {
    let events = [
        message_start(),
        json!({"type": "message_delta",
               "delta": {"stop_reason": "refusal",
                         "stop_details": {"type": "refusal", "category": "cyber",
                                          "explanation": "This looks like exploit development."}},
               "usage": {"output_tokens": 0}}),
        json!({"type": "message_stop"}),
    ];
    let script = Script::default().answering(200, sse(&events));
    let completion = run(&spec(), &script, request(opening()))
        .outcome
        .expect("a refusal is the provider's answer, not a broken stream");

    assert_eq!(completion.finish_reason, Some(FinishReason::ContentFilter));
    assert_eq!(
        completion.provider_failure_cause,
        Some(ProviderFailureCause::NonRetryable)
    );
    let detail = completion.provider_failure_detail.expect("a reason");
    assert!(detail.contains("cyber"), "{detail}");
    assert!(detail.contains("exploit development"), "{detail}");
    assert!(completion.provider_state_json.is_none());
}

#[test]
fn an_overload_reported_inside_an_open_stream_settles_as_a_retryable_failure_with_its_usage() {
    let events = [
        message_start(),
        json!({"type": "error",
               "error": {"type": "overloaded_error", "message": "Overloaded"}}),
    ];
    let script = Script::default().answering(200, sse(&events));
    let completion = run(&spec(), &script, request(opening()))
        .outcome
        .expect("message_start billed tokens, so the failure settles with them");

    assert_eq!(completion.finish_reason, Some(FinishReason::ProviderError));
    assert_eq!(completion.provider_failure_cause, None);
    assert_eq!(completion.provider_failure_detail.as_deref(), Some("Overloaded"));
    assert_eq!(completion.usage.input_tokens, Some(3210));
}

#[test]
fn an_overload_reported_before_any_usage_is_an_upstream_failure() {
    let events = [
        json!({"type": "message_start", "message": {"id": "msg_01", "model": MODEL, "content": []}}),
        json!({"type": "error",
               "error": {"type": "overloaded_error", "message": "Overloaded"}}),
    ];
    let script = Script::default().answering(200, sse(&events));
    let turn = run(&spec(), &script, request(opening()));

    assert!(
        matches!(&turn.outcome, Err(ProviderError::Upstream { message, .. }) if message == "Overloaded"),
        "{:?}",
        turn.outcome.err()
    );
}

#[test]
fn a_response_that_outgrew_the_context_window_is_recognised_as_overflow() {
    let mut events = vec![message_start()];
    events.extend(stop("model_context_window_exceeded"));
    let script = Script::default().answering(200, sse(&events));
    let turn = run(&spec(), &script, request(opening()));

    assert!(
        matches!(&turn.outcome, Err(ProviderError::BadRequest(detail)) if detail.contains("exceeded the context window")),
        "{:?}",
        turn.outcome.err()
    );
}

#[test]
fn a_stream_that_closes_before_message_stop_settles_only_as_an_interruption() {
    let events = [
        message_start(),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "text", "text": "partial"}}),
    ];
    let script = Script::default().answering(200, sse(&events));
    let completion = run(&spec(), &script, request(opening()))
        .outcome
        .expect("message_start billed tokens, so the cut-off settles with them");

    assert_eq!(completion.finish_reason, None);
    assert!(completion.content.is_none());
    assert!(completion.tool_calls.is_empty());
    assert!(completion.provider_state_json.is_none());
    assert_eq!(completion.usage.input_tokens, Some(3210));
}

#[test]
fn a_sentinel_appended_by_a_gateway_after_the_last_event_is_ignored() {
    let wire = format!("{}data: [DONE]\n\n", text_turn_wire("done"));
    let script = Script::default().answering(200, wire);
    let completion = run(&spec(), &script, request(opening())).outcome.expect("settles");

    assert_eq!(completion.content.as_deref(), Some("done"));
}

#[test]
fn an_empty_balance_named_only_in_prose_is_a_bad_request_that_shows_the_message() {
    // The API gives this 400 no error code, and its docs say not to match on
    // messages, so the turn ends on the provider's own words.
    let body = r#"{"type":"error","error":{"type":"invalid_request_error","message":"Your credit balance is too low to access the Anthropic API."}}"#;
    let script = Script::default().answering(400, body);
    let turn = run(&spec(), &script, request(opening()));

    assert!(
        matches!(&turn.outcome, Err(ProviderError::BadRequest(detail)) if detail.contains("credit balance is too low")),
        "{:?}",
        turn.outcome.err()
    );
}

#[test]
fn a_billing_refusal_is_reported_as_quota() {
    let body = r#"{"type":"error","error":{"type":"billing_error","message":"Billing issue."}}"#;
    let script = Script::default().answering(402, body);
    let turn = run(&spec(), &script, request(opening()));

    assert!(
        matches!(turn.outcome, Err(ProviderError::QuotaExhausted)),
        "{:?}",
        turn.outcome.err()
    );
}

const SPEND_CAP_CODES: [&str; 3] = [
    "enforced_spend_limit_reached",
    "contract_spend_limit_reached",
    "linked_organization_spend_limit_reached",
];

fn spend_cap(code: &str) -> Value {
    json!({"type": "error", "error": {"type": "rate_limit_error",
           "message": "Spend limit reached.", "details": {"error_code": code}}})
}

#[test]
fn a_spend_cap_refusal_is_reported_as_quota() {
    for code in SPEND_CAP_CODES {
        let script = Script::default().answering(429, spend_cap(code).to_string());
        let turn = run(&spec(), &script, request(opening()));
        assert!(matches!(turn.outcome, Err(ProviderError::QuotaExhausted)), "{code}");
    }
}

#[test]
fn a_spend_cap_reported_inside_an_open_stream_ends_as_the_http_refusal_does() {
    for code in SPEND_CAP_CODES {
        let script = Script::default().answering(200, sse(&[message_start(), spend_cap(code)]));
        let turn = run(&spec(), &script, request(opening()));
        assert!(
            matches!(turn.outcome, Err(ProviderError::QuotaExhausted)),
            "{code}: {:?}",
            turn.outcome
        );
    }
}

#[test]
fn the_api_overload_status_is_an_upstream_failure_with_the_key_masked() {
    let body = format!(r#"{{"type":"error","error":{{"type":"overloaded_error","message":"busy, key {KEY}"}}}}"#);
    let script = Script::default().answering(529, body);
    let turn = run(&spec(), &script, request(opening()));

    let Err(ProviderError::Upstream { message, .. }) = turn.outcome else {
        panic!("expected an upstream failure");
    };
    assert!(!message.contains(KEY), "{message}");
}

#[test]
fn prompt_caching_marks_the_static_prefix_and_asks_for_the_tail_with_the_provider_lifetime() {
    for (ttl, expected) in [
        (CacheTtl::FiveMinutes, json!({"type": "ephemeral"})),
        (CacheTtl::OneHour, json!({"type": "ephemeral", "ttl": "1h"})),
    ] {
        let mut spec = spec();
        spec.protocol = ConfiguredProtocol::AnthropicMessages(AnthropicMessagesOptions {
            cache_ttl: ttl,
            ..AnthropicMessagesOptions::default()
        });
        let mut cached = request(opening());
        cached.options.provider.prompt_caching = true;
        let script = Script::default().answering(200, text_turn_wire("done"));
        run(&spec, &script, cached).outcome.expect("settles");

        let body = &script.bodies()[0];
        assert_eq!(body["cache_control"], expected, "{ttl:?}");
        assert_eq!(body["system"][0]["cache_control"], expected, "{ttl:?}");
        assert_eq!(body["tools"][0]["cache_control"], expected, "{ttl:?}");
    }
}

#[test]
fn a_required_call_is_asked_for_with_auto_and_enforced_when_the_answer_arrives() {
    let mut required = request(opening());
    required.tool_choice = ToolChoice::Required;
    let script = Script::default().answering(200, text_turn_wire("I will not call it"));
    let turn = run(&spec(), &script, required);

    // Current models refuse a forced choice outright, so none is sent.
    assert!(script.bodies()[0].get("tool_choice").is_none());
    assert!(matches!(turn.outcome, Err(ProviderError::Malformed(_))));
}

#[test]
fn a_named_tool_is_not_satisfied_by_a_call_to_a_different_tool() {
    let mut named = request(opening());
    named.tool_choice = ToolChoice::Named(ToolName::new("write_file").expect("tool"));
    // The model calls `read_file`, which was advertised but is not the one named.
    let script = Script::default().answering(200, tool_turn_wire());
    let turn = run(&spec(), &script, named);

    assert!(matches!(turn.outcome, Err(ProviderError::Malformed(_))));

    let mut named = request(opening());
    named.tool_choice = ToolChoice::Named(ToolName::new("read_file").expect("tool"));
    let script = Script::default().answering(200, tool_turn_wire());
    assert!(run(&spec(), &script, named).outcome.is_ok());
}

#[test]
fn choosing_no_tool_keeps_the_tool_list_so_history_and_cache_stay_valid() {
    let mut none = request(opening());
    none.tool_choice = ToolChoice::None;
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, none).outcome.expect("settles");

    let body = &script.bodies()[0];
    assert_eq!(body["tool_choice"], json!({"type": "none"}));
    assert_eq!(body["tools"][0]["name"], "read_file");
}

#[test]
fn a_tool_name_the_api_cannot_take_is_refused_before_anything_is_sent() {
    let mut dotted = request(opening());
    dotted.tools[0].name = ToolName::new("files.read").expect("tool");
    let script = Script::default();
    let turn = run(&spec(), &script, dotted);

    assert!(matches!(turn.outcome, Err(ProviderError::BadRequest(_))));
    assert!(script.sent().is_empty());
}

#[test]
fn a_failed_result_is_marked_as_an_error_and_never_sent_empty() {
    let spec = spec();
    let script = Script::default().answering(200, tool_turn_wire());
    let first = run(&spec, &script, request(opening())).outcome.expect("first turn");
    let mut history = after_tool_turn(&spec, &first);
    history.pop();
    history.push(Message::tool_result(
        ToolCallId::new("toolu_01").expect("id"),
        ToolName::new("read_file").expect("tool"),
        "",
        ToolStatus::Error,
    ));

    let script = Script::default().answering(200, text_turn_wire("it failed"));
    run(&spec, &script, request(history)).outcome.expect("settles");

    assert_eq!(
        script.bodies()[0]["messages"][2]["content"][0],
        json!({"type": "tool_result", "tool_use_id": "toolu_01", "content": "(no output)",
               "is_error": true})
    );
}

fn models_page(ids: &[&str], next: Option<&str>) -> String {
    let data: Vec<Value> = ids
        .iter()
        .map(|id| {
            json!({"id": id, "display_name": format!("Model {id}"),
                   "max_input_tokens": 500_000, "max_tokens": 32_000,
                   "capabilities": {"image_input": {"supported": false},
                       "thinking": {"types": {"adaptive": {"supported": true}}},
                       "effort": {"high": {"supported": true}}}})
        })
        .collect();
    json!({"data": data, "has_more": next.is_some(), "last_id": next}).to_string()
}

fn live_catalog(
    spec: &ConfiguredProviderSpec,
    script: &Script,
) -> Result<
    Vec<trogonai_harness_gateway::model_catalog::CatalogEntry>,
    trogonai_harness_gateway::model_catalog::CatalogFailureError,
> {
    let timing = ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer));
    futures_executor::block_on(bundle(spec).live_catalog(
        script,
        &timing,
        Some(KEY),
        &trogonai_harness_host::CancelToken::new(),
    ))
}

#[test]
fn the_model_list_is_fetched_page_by_page_with_the_providers_key_and_version() {
    let script = Script::default()
        .answering(
            200,
            models_page(&["claude-new-1", "claude-new-2"], Some("claude-new-2")),
        )
        .answering(200, models_page(&["claude-new-3"], None));
    let models = futures_executor::block_on(provider(&spec(), &script).models()).expect("a model list");

    let ids: Vec<&str> = models.iter().map(ModelId::as_str).collect();
    // The spec's own declared model is offered too, though the list omits it.
    assert_eq!(ids, ["claude-new-1", "claude-new-2", "claude-new-3", MODEL]);
    let sent = script.sent();
    assert_eq!(sent[0].url, "https://api.anthropic.com/v1/models?limit=1000");
    assert_eq!(
        sent[1].url,
        "https://api.anthropic.com/v1/models?limit=1000&after_id=claude-new-2"
    );
    for request in &sent {
        assert_eq!(header(request, "x-api-key"), Some(KEY));
        assert_eq!(header(request, "anthropic-version"), Some("2026-10-21"));
        assert!(request.body.is_none());
    }
}

#[test]
fn a_listed_model_takes_its_limits_from_the_api_and_a_declared_one_keeps_its_own() {
    let mut spec = spec();
    spec.model_metadata[0].context_window = Some(123_456);
    let script = Script::default().answering(200, models_page(&[MODEL, "claude-new-1"], None));
    let entries = live_catalog(&spec, &script).expect("a model list");

    assert_eq!(entries.len(), 2);
    // Declared in the provider's settings: the person's description wins.
    assert_eq!(entries[0].id.as_str(), MODEL);
    assert_eq!(entries[0].context_window, 123_456);
    assert!(entries[0].has_vision);
    // Known only from the listing.
    assert_eq!(entries[1].id.as_str(), "claude-new-1");
    assert_eq!(entries[1].context_window, 500_000);
    assert_eq!(entries[1].max_tokens, 32_000);
    assert!(!entries[1].has_vision);
    assert!(entries[1].has_reasoning);
    assert!(entries[1].has_explicit_caching);
    assert_eq!(
        entries[1].name.as_ref().map(|name| name.as_str()),
        Some("Model claude-new-1")
    );
}

#[test]
fn a_refused_model_list_says_the_credential_was_the_problem() {
    let script = Script::default().answering(401, r#"{"type":"error"}"#);
    let failure = live_catalog(&spec(), &script).expect_err("a refusal");

    assert_eq!(
        failure.category,
        trogonai_harness_gateway::model_catalog::FailureCategory::Authentication
    );
    assert!(!failure.retryable);
}

#[test]
fn a_chat_completions_provider_lists_only_what_it_declares_and_asks_nobody() {
    let mut spec = spec();
    spec.auth = ConfiguredAuth::Bearer;
    spec.protocol = ConfiguredProtocol::OpenaiChatCompletions {
        system_messages: trogonai_harness_gateway::SystemMessages::Separate,
        reasoning_effort: None,
        tool_choice_mode: trogonai_harness_gateway::ToolChoiceMode::Omit,
        fallback_models: Vec::new(),
        list_models: false,
    };
    let script = Script::default();
    let entries = live_catalog(&spec, &script).expect("the declared models");

    assert_eq!(entries.len(), 1);
    assert!(!entries[0].has_explicit_caching);
    assert!(script.sent().is_empty());
}

/// A chat-completions provider whose definition says it has a model listing.
fn listing_chat_spec() -> ConfiguredProviderSpec {
    let mut spec = spec();
    spec.auth = ConfiguredAuth::Bearer;
    spec.protocol = ConfiguredProtocol::OpenaiChatCompletions {
        system_messages: trogonai_harness_gateway::SystemMessages::Separate,
        reasoning_effort: None,
        tool_choice_mode: trogonai_harness_gateway::ToolChoiceMode::Omit,
        fallback_models: Vec::new(),
        list_models: true,
    };
    spec
}

const CHAT_LISTING: &str = r#"{"object":"list","data":[
    {"id":"claude-opus-5-5","type":"chat","name":"Opus","limit":{"context":200000,"output":8000}},
    {"id":"kimi-k3","type":"chat","name":"Kimi K3","capabilities":{"tools":{"supported":true}},
     "modalities":{"input":["text","image/png"]},"limit":{"context":1048576,"output":262144}},
    {"id":"embed-1","type":"embedding"}
]}"#;

#[test]
fn a_chat_completions_provider_that_lists_models_asks_for_them_with_its_bearer_key() {
    let mut spec = listing_chat_spec();
    spec.model_metadata[0].context_window = Some(123_456);
    let script = Script::default().answering(200, CHAT_LISTING);
    let entries = live_catalog(&spec, &script).expect("a model list");

    let ids: Vec<&str> = entries.iter().map(|entry| entry.id.as_str()).collect();
    assert_eq!(ids, [MODEL, "kimi-k3"]);
    // Declared in the provider's settings: the person's description wins.
    assert_eq!(entries[0].context_window, 123_456);
    // Known only from the listing.
    assert_eq!(entries[1].context_window, 1_048_576);
    assert_eq!(entries[1].max_tokens, 262_144);
    assert!(entries[1].has_tool_use);
    assert!(entries[1].has_vision);
    assert_eq!(entries[1].name.as_ref().map(|name| name.as_str()), Some("Kimi K3"));

    let sent = script.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://api.anthropic.com/v1/models");
    assert_eq!(
        header(&sent[0], "authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert_eq!(header(&sent[0], "anthropic-version"), None);
    assert!(
        header(&sent[0], "user-agent").is_some_and(|agent| agent.starts_with("trogonai/")),
        "{:?}",
        sent[0].headers
    );
}

#[test]
fn a_chat_completions_provider_describes_a_model_from_its_listing() {
    let script = Script::default().answering(200, CHAT_LISTING);
    let described = describe(&listing_chat_spec(), &script, "kimi-k3")
        .expect("an answer")
        .expect("a description");
    assert_eq!(described.context_window, Some(1_048_576));

    let script = Script::default().answering(200, CHAT_LISTING);
    assert_eq!(describe(&listing_chat_spec(), &script, "embed-1"), Ok(None));
}

fn describe(
    spec: &ConfiguredProviderSpec,
    script: &Script,
    model: &str,
) -> Result<Option<ConfiguredModelMetadata>, trogonai_harness_gateway::model_catalog::CatalogFailureError> {
    let timing = ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer));
    futures_executor::block_on(bundle(spec).describe_model(
        script,
        &timing,
        model,
        Some(KEY),
        &trogonai_harness_host::CancelToken::new(),
    ))
}

#[test]
fn one_model_is_described_by_asking_for_it_by_id() {
    let row = r#"{"id":"claude-next-1","max_input_tokens":300000,"max_tokens":20000,
        "capabilities":{"image_input":{"supported":false},"effort":{"high":{"supported":true}}}}"#;
    let script = Script::default().answering(200, row);
    let described = describe(&spec(), &script, "claude-next-1")
        .expect("an answer")
        .expect("a description");

    assert_eq!(described.id, "claude-next-1");
    assert_eq!(described.context_window, Some(300_000));
    assert_eq!(described.max_output_tokens, Some(20_000));
    assert_eq!(described.supports_vision, Some(false));
    assert_eq!(described.reasoning_efforts, ["high"]);
    let sent = script.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://api.anthropic.com/v1/models/claude-next-1");
    assert_eq!(header(&sent[0], "x-api-key"), Some(KEY));
    assert_eq!(header(&sent[0], "anthropic-version"), Some("2026-10-21"));
}

#[test]
fn a_model_the_provider_does_not_know_has_no_description_and_that_is_not_a_failure() {
    let script = Script::default().answering(404, r#"{"type":"error"}"#);

    assert_eq!(describe(&spec(), &script, "claude-next-1"), Ok(None));
}

#[test]
fn a_description_of_some_other_model_is_refused() {
    let script = Script::default().answering(200, r#"{"id":"claude-other","max_tokens":1}"#);

    assert!(describe(&spec(), &script, "claude-next-1").is_err());
}

#[test]
fn an_alias_is_described_by_the_dated_release_the_api_resolves_it_to() {
    let row = r#"{"id":"claude-haiku-4-5-20251001","max_tokens":64000,
        "capabilities":{"thinking":{"types":{"adaptive":{"supported":false}}}}}"#;
    let script = Script::default().answering(200, row);
    let described = describe(&spec(), &script, "claude-haiku-4-5")
        .expect("an answer")
        .expect("a description");

    assert_eq!(described.id, "claude-haiku-4-5");
    assert_eq!(described.thinking, ThinkingMode::Omitted);
}

#[test]
fn a_model_whose_id_only_starts_with_the_asked_one_is_refused() {
    for other in ["claude-next-1-mini", "claude-next-1-2025", "claude-next-10"] {
        let script = Script::default().answering(200, format!(r#"{{"id":"{other}","max_tokens":1}}"#));

        assert!(describe(&spec(), &script, "claude-next-1").is_err(), "{other}");
    }
}

#[test]
fn nobody_is_asked_about_a_described_model_or_an_id_that_cannot_be_a_path() {
    let script = Script::default();

    // Declared in the provider's own definition.
    assert_eq!(describe(&spec(), &script, MODEL), Ok(None));
    // A slash would change which resource is asked for.
    assert_eq!(describe(&spec(), &script, "vendor/model"), Ok(None));
    assert!(script.sent().is_empty());
}

fn saved_replay(spec: &ConfiguredProviderSpec, parts_json: &str) -> ProviderReplay {
    ProviderReplay {
        source: ProviderSelection {
            provider: bundle(spec).provider_id(),
            model: ModelId::new(MODEL).expect("model"),
        },
        parts_json: parts_json.to_owned(),
    }
}

fn call(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).expect("id"),
        ToolName::new("read_file").expect("tool"),
        "{}".to_owned(),
    )
}

const TWO_CALL_REPLAY: &str = r#"{"anthropic_messages":{"content":[{"type":"thinking","thinking":"plan","signature":"sig"},{"type":"text","text":"Reading both."},{"type":"tool_use","id":"a"},{"type":"tool_use","id":"b"}]},"_tool_call_ids":["a","b"]}"#;

#[test]
fn a_saved_turn_whose_calls_are_all_present_is_kept_byte_for_byte() {
    let replay = saved_replay(&spec(), TWO_CALL_REPLAY);
    let kept = project_configured_replay(Some(&replay), &[call("a"), call("b")], true, true).expect("projects");

    assert_eq!(kept, Some(replay));
}

#[test]
fn dropping_a_call_keeps_the_thinking_and_rewrites_the_call_list() {
    let replay = saved_replay(&spec(), TWO_CALL_REPLAY);
    let kept = project_configured_replay(Some(&replay), &[call("b")], true, true)
        .expect("projects")
        .expect("something is kept");

    assert_eq!(
        serde_json::from_str::<Value>(&kept.parts_json).expect("json"),
        json!({"anthropic_messages": {"content": [
            {"type": "thinking", "thinking": "plan", "signature": "sig"},
            {"type": "text", "text": "Reading both."},
            {"type": "tool_use", "id": "b"},
        ]}, "_tool_call_ids": ["b"]})
    );
}

#[test]
fn discarding_prose_keeps_the_thinking_and_the_calls() {
    let replay = saved_replay(&spec(), TWO_CALL_REPLAY);
    let kept = project_configured_replay(Some(&replay), &[call("a"), call("b")], false, true)
        .expect("projects")
        .expect("something is kept");

    let kinds: Vec<String> =
        serde_json::from_str::<Value>(&kept.parts_json).expect("json")["anthropic_messages"]["content"]
            .as_array()
            .expect("blocks")
            .iter()
            .map(|block| block["type"].as_str().expect("type").to_owned())
            .collect();
    assert_eq!(kinds, ["thinking", "tool_use", "tool_use"]);
}

#[test]
fn a_saved_turn_is_dropped_when_reasoning_is_not_wanted_or_the_calls_are_not_its_own() {
    let replay = saved_replay(&spec(), TWO_CALL_REPLAY);

    assert_eq!(
        project_configured_replay(Some(&replay), &[call("a"), call("b")], true, false),
        Ok(None)
    );
    assert_eq!(
        project_configured_replay(Some(&replay), &[call("stranger")], true, true),
        Ok(None)
    );
}

#[test]
fn each_configured_protocol_reads_only_its_own_saved_turns() {
    let chat = saved_replay(&spec(), r#"{"reasoning":"plan","_tool_call_ids":[]}"#);
    // The chat-completions grammar still projects its own document.
    assert_eq!(project_configured_replay(Some(&chat), &[], true, true), Ok(Some(chat)));
    // A document naming the Anthropic grammar is never read as a chat one,
    // even when it is malformed for its own grammar.
    let malformed = saved_replay(
        &spec(),
        r#"{"anthropic_messages":{"content":[{"type":"mystery"}]},"_tool_call_ids":[]}"#,
    );
    assert!(project_configured_replay(Some(&malformed), &[], true, true).is_err());
}

fn named_tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("tool"),
        description: format!("The {name} tool"),
        input_schema: json!({"type": "object", "properties": {"command": {"type": "string"}}}),
        risk: ToolRisk::Reversible,
        permission_target: Default::default(),
        permission_category: None,
    }
}

fn shell_request(messages: Vec<Message>) -> ProviderRequest {
    let mut request = request(messages);
    request.tools = vec![named_tool("shell"), named_tool("shell_session"), read_tool()];
    request.options.provider.prompt_caching = true;
    request
}

fn tool_names(body: &Value) -> Vec<String> {
    body["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .map(|tool| tool["name"].as_str().expect("name").to_owned())
        .collect()
}

#[test]
fn a_model_with_tool_search_loads_shell_session_only_when_it_searches_for_it() {
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, shell_request(opening()))
        .outcome
        .expect("settles");

    let body = &script.bodies()[0];
    assert_eq!(
        tool_names(body),
        ["tool_search_tool_regex", "shell", "read_file", "shell_session"]
    );
    let tools = body["tools"].as_array().expect("tools");
    assert_eq!(
        tools[0],
        json!({"type": "tool_search_tool_regex_20251119", "name": "tool_search_tool_regex"})
    );
    for loaded in &tools[..3] {
        assert!(loaded.get("defer_loading").is_none(), "{loaded}");
    }
    assert_eq!(tools[3]["defer_loading"], true);
    // The breakpoint closes the loaded tools; the API refuses one on a deferred tool.
    assert_eq!(tools[2]["cache_control"], json!({"type": "ephemeral"}));
    assert!(tools[3].get("cache_control").is_none());
    assert_eq!(
        header(&script.sent()[0], "anthropic-beta").map(|betas| betas.contains("tool")),
        Some(false)
    );
}

#[test]
fn a_model_without_tool_search_or_a_request_naming_shell_session_sends_it_loaded() {
    let mut legacy = spec();
    legacy.model_metadata[0].thinking = ThinkingMode::Omitted;
    let mut named = shell_request(opening());
    named.tool_choice = ToolChoice::Named(ToolName::new("shell_session").expect("tool"));
    for (spec, request) in [(legacy, shell_request(opening())), (spec(), named)] {
        let script = Script::default().answering(200, text_turn_wire("done"));
        // Only what was sent matters here: a named call answered with text is refused.
        let _ = run(&spec, &script, request).outcome;

        let body = &script.bodies()[0];
        assert_eq!(tool_names(body), ["shell", "shell_session", "read_file"]);
        assert!(!body["tools"].to_string().contains("defer_loading"));
    }
}

/// A turn that searches for `shell_session`, then calls it.
fn tool_search_turn_wire() -> String {
    let mut events = vec![
        message_start(),
        json!({"type": "content_block_start", "index": 0,
               "content_block": {"type": "server_tool_use", "id": "srvtoolu_01",
                                 "name": "tool_search_tool_regex", "input": {}}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "input_json_delta", "partial_json": "{\"pattern\":"}}),
        json!({"type": "content_block_delta", "index": 0,
               "delta": {"type": "input_json_delta", "partial_json": "\"tty\"}"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "content_block_start", "index": 1,
               "content_block": {"type": "tool_search_tool_result", "tool_use_id": "srvtoolu_01",
                                 "content": {"type": "tool_search_tool_search_result",
                                             "tool_references": [{"type": "tool_reference",
                                                                  "tool_name": "shell_session"}]}}}),
        json!({"type": "content_block_stop", "index": 1}),
        json!({"type": "content_block_start", "index": 2,
               "content_block": {"type": "tool_use", "id": "toolu_01", "name": "shell_session",
                                 "input": {}}}),
        json!({"type": "content_block_delta", "index": 2,
               "delta": {"type": "input_json_delta",
                         "partial_json": "{\"action\":\"run\",\"command\":\"python3\",\"tty\":true}"}}),
        json!({"type": "content_block_stop", "index": 2}),
    ];
    events.extend(stop("tool_use"));
    sse(&events)
}

#[test]
fn a_tool_search_settles_on_the_call_it_found_and_goes_back_with_the_turn() {
    let spec = spec();
    let script = Script::default()
        .answering(200, tool_search_turn_wire())
        .answering(200, text_turn_wire("started"))
        .answering(200, text_turn_wire("started"));
    let first = run(&spec, &script, shell_request(opening()));
    // The search ran on the API: nothing here streams or runs it.
    assert_eq!(
        first.events[0],
        StreamEvent::ToolCallStarted {
            id: ToolCallId::new("toolu_01").expect("id"),
            name: ToolName::new("shell_session").expect("tool"),
        }
    );
    let first = first.outcome.expect("first turn");
    assert_eq!(first.tool_calls.len(), 1);
    assert_eq!(first.tool_calls[0].name.as_str(), "shell_session");

    let mut history = after_tool_turn(&spec, &first);
    history[3] = Message::tool_result(
        ToolCallId::new("toolu_01").expect("id"),
        ToolName::new("shell_session").expect("tool"),
        ">>>",
        ToolStatus::Success,
    );
    run(&spec, &script, shell_request(history.clone()))
        .outcome
        .expect("second turn");
    assert_eq!(
        script.bodies()[1]["messages"][1],
        json!({"role": "assistant", "content": [
            {"type": "server_tool_use", "id": "srvtoolu_01", "name": "tool_search_tool_regex",
             "input": {"pattern": "tty"}},
            {"type": "tool_search_tool_result", "tool_use_id": "srvtoolu_01",
             "content": {"type": "tool_search_tool_search_result",
                         "tool_references": [{"type": "tool_reference", "tool_name": "shell_session"}]}},
            {"type": "tool_use", "id": "toolu_01", "name": "shell_session",
             "input": {"action": "run", "command": "python3", "tty": true}},
        ]})
    );

    // A model that cannot search is not sent the search it never declared.
    let mut legacy = spec.clone();
    legacy.model_metadata[0].thinking = ThinkingMode::Omitted;
    run(&legacy, &script, shell_request(history))
        .outcome
        .expect("third turn");
    assert_eq!(
        script.bodies()[2]["messages"][1],
        json!({"role": "assistant", "content": [
            {"type": "tool_use", "id": "toolu_01", "name": "shell_session",
             "input": {"action": "run", "command": "python3", "tty": true}},
        ]})
    );
}

#[test]
fn a_saved_turn_still_matches_a_call_the_runtime_renamed() {
    let replay = saved_replay(&spec(), TWO_CALL_REPLAY);
    let mut renamed = call("a-r2");
    renamed.issued_as = Some(trogonai_harness_types::IssuedCallId {
        id: ToolCallId::new("a").expect("id"),
        source: replay.source.clone(),
    });

    let kept = project_configured_replay(Some(&replay), &[renamed.clone(), call("b")], true, true).expect("projects");
    assert_eq!(kept, Some(replay.clone()));

    let fewer = project_configured_replay(Some(&replay), &[renamed], true, true)
        .expect("projects")
        .expect("something is kept");
    assert_eq!(
        serde_json::from_str::<Value>(&fewer.parts_json).expect("json")["_tool_call_ids"],
        json!(["a"])
    );
}
