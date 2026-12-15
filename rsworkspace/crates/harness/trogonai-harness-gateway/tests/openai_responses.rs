#![allow(clippy::expect_used, clippy::panic)]
//! The OpenAI Responses protocol, driven through a configured provider the
//! way a turn drives it: real encoder, real stream reducer, scripted HTTP.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Value, json};
use trogonai_harness_contracts::provider::{
    Delivery, NetworkFailureCause, ProviderError, ProviderRequest, RequestOptions, StreamEvent, StreamProvider,
    ToolChoice, VerifiedImages,
};
use trogonai_harness_contracts::tool::{ToolRisk, ToolSpec};
use trogonai_harness_gateway::{
    ConfiguredAuth, ConfiguredModelMetadata, ConfiguredProtocol, ConfiguredProviderSpec, ConfiguredStreamProvider,
    ConfiguredStreamTiming, bundle, project_configured_replay,
};
use trogonai_harness_host::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::chat::ProviderReplay;
use trogonai_harness_types::completion::{ProviderCompletion, ProviderFailureCause};
use trogonai_harness_types::provider::ProviderSelection;
use trogonai_harness_types::turn::FinishReason;
use trogonai_harness_types::{Credential, EffortName, Message, ModelId, ToolCall, ToolCallId, ToolName, ToolStatus};

const MODEL: &str = "gpt-6.2";
const KEY: &str = "\x73k-proj-rust-fixture-key";

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

type Reply = (u16, Vec<(String, String)>, String, usize);

/// Answers each request with the next scripted reply and keeps what was sent.
#[derive(Clone, Default)]
struct Script {
    replies: Arc<Mutex<Vec<Reply>>>,
    sent: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Script {
    fn answering(self, status: u16, body: impl Into<String>) -> Self {
        self.reply(status, &[], body, usize::MAX)
    }

    fn reply(self, status: u16, headers: &[(&str, &str)], body: impl Into<String>, chunk: usize) -> Self {
        self.replies.lock().expect("replies").push((
            status,
            headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
            body.into(),
            chunk,
        ));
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
        let (status, headers, body, chunk) = self.replies.lock().expect("replies").remove(0);
        let chunks: Vec<Result<Bytes, HttpError>> = body
            .as_bytes()
            .chunks(chunk.min(body.len().max(1)))
            .map(|piece| Ok(Bytes::copy_from_slice(piece)))
            .collect();
        Ok(HttpResponse {
            status,
            headers: headers.into_iter().collect::<BTreeMap<_, _>>(),
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

fn spec() -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: "openai".to_owned(),
        base_url: "https://api.openai.com/v1".to_owned(),
        auth: ConfiguredAuth::Bearer,
        protocol: ConfiguredProtocol::OpenaiResponses { list_models: false },
        reviewer_model: None,
        binding_identity: [9; 32],
        model_metadata: vec![ConfiguredModelMetadata {
            id: MODEL.to_owned(),
            context_window: Some(400_000),
            max_output_tokens: Some(128_000),
            supports_tool_use: Some(true),
            reasoning_efforts: vec!["low".to_owned(), "medium".to_owned(), "high".to_owned()],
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

fn with_effort(mut request: ProviderRequest, effort: &str) -> ProviderRequest {
    request.options.provider.reasoning = Some(EffortName::new(effort).expect("effort"));
    request
}

fn opening() -> Vec<Message> {
    vec![
        Message::system("You are a careful engineer."),
        Message::system("The project uses TOML."),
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

fn completed(usage: Value) -> Value {
    json!({"type": "response.completed",
           "response": {"id": "resp_1", "status": "completed", "usage": usage}})
}

/// Reasoning, then a short note, then one tool call: what a tool turn looks
/// like on the Responses API.
fn tool_turn_wire() -> String {
    sse(&[
        json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"id": "rs_1", "type": "reasoning", "summary": []}}),
        json!({"type": "response.reasoning_summary_text.delta", "output_index": 0,
               "item_id": "rs_1", "summary_index": 0, "delta": "The config is in the root."}),
        json!({"type": "response.output_item.done", "output_index": 0,
               "item": {"id": "rs_1", "type": "reasoning",
                        "summary": [{"type": "summary_text", "text": "The config is in the root."}],
                        "encrypted_content": "opaque-reasoning"}}),
        json!({"type": "response.output_item.added", "output_index": 1,
               "item": {"id": "fc_1", "type": "function_call", "call_id": "call_1",
                        "name": "read_file", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 1,
               "item_id": "fc_1", "delta": "{\"path\":"}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 1,
               "item_id": "fc_1", "delta": "\"app.toml\"}"}),
        json!({"type": "response.output_item.done", "output_index": 1,
               "item": {"id": "fc_1", "type": "function_call", "call_id": "call_1",
                        "name": "read_file", "arguments": "{\"path\":\"app.toml\"}",
                        "status": "completed"}}),
        completed(json!({"input_tokens": 120, "output_tokens": 40,
                         "input_tokens_details": {"cached_tokens": 100},
                         "output_tokens_details": {"reasoning_tokens": 20}})),
    ])
}

fn text_turn_wire(text: &str) -> String {
    sse(&[
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"id": "msg_1", "type": "message", "role": "assistant", "content": []}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
               "item_id": "msg_1", "delta": text}),
        completed(json!({"input_tokens": 10, "output_tokens": 2})),
    ])
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request.headers.get(name).map(String::as_str)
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

/// The assistant turn and its tool result, as the turn loop would store them.
fn after_tool_turn(replay: Option<ProviderReplay>, completion: &ProviderCompletion) -> Vec<Message> {
    let mut messages = opening();
    messages.push(Message::Assistant {
        content: completion.content.clone(),
        tool_calls: completion.tool_calls.clone(),
        provider_replay: replay,
        standalone_response: false,
    });
    messages.push(Message::tool_result(
        ToolCallId::new("call_1").expect("id"),
        ToolName::new("read_file").expect("tool"),
        "debug = true",
        ToolStatus::Success,
    ));
    messages
}

fn settled_tool_turn() -> ProviderCompletion {
    let script = Script::default().answering(200, tool_turn_wire());
    run(&spec(), &script, with_effort(request(opening()), "high"))
        .outcome
        .expect("the tool turn settles")
}

fn input_types(body: &Value) -> Vec<String> {
    body["input"]
        .as_array()
        .expect("input")
        .iter()
        .map(|item| {
            item["type"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("role:{}", item["role"].as_str().unwrap_or("?")))
        })
        .collect()
}

#[test]
fn a_turn_is_posted_to_the_responses_url_with_the_bearer_key() {
    let script = Script::default().answering(200, text_turn_wire("done"));
    let completion = run(&spec(), &script, request(opening())).outcome.expect("settles");

    assert_eq!(completion.content.as_deref(), Some("done"));
    let sent = script.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url, "https://api.openai.com/v1/responses");
    assert_eq!(
        header(&sent[0], "authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
    assert_eq!(header(&sent[0], "accept"), Some("text/event-stream"));
    assert!(header(&sent[0], "user-agent").is_some());
}

#[test]
fn instructions_open_the_input_as_one_developer_message_ahead_of_the_conversation() {
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, request(opening())).outcome.expect("settles");

    let body = &script.bodies()[0];
    assert_eq!(body["model"], MODEL);
    assert_eq!(body["stream"], true);
    assert_eq!(body["store"], false);
    // Not the top-level field: newer models bill that uncached on every request, outside
    // the prefix the provider caches.
    assert!(body.get("instructions").is_none(), "{body}");
    assert_eq!(
        body["input"],
        json!([
            {"role": "developer", "content": "You are a careful engineer.\n\nThe project uses TOML."},
            {"role": "user", "content": [{"type": "input_text", "text": "Read the config."}]}
        ])
    );
}

#[test]
fn a_selected_effort_is_sent_beside_the_function_tools() {
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, with_effort(request(opening()), "high"))
        .outcome
        .expect("settles");

    let body = &script.bodies()[0];
    assert_eq!(body["reasoning"], json!({"effort": "high", "summary": "auto"}));
    assert_eq!(body["include"], json!(["reasoning.encrypted_content"]));
    assert_eq!(
        body["tools"],
        json!([{"type": "function", "name": "read_file", "description": "Read a file",
                "parameters": {"type": "object", "properties": {"path": {"type": "string"}}},
                "strict": false}])
    );
    assert_eq!(body["tool_choice"], "auto");
    // The direct Codex route's own choices are not a configured provider's.
    for absent in ["text", "service_tier", "parallel_tool_calls", "max_output_tokens"] {
        assert!(body.get(absent).is_none(), "{absent} in {body}");
    }
}

#[test]
fn an_effort_is_sent_under_the_name_the_metadata_gives_it() {
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, with_effort(request(opening()), "minimal"))
        .outcome
        .expect("settles");

    assert_eq!(script.bodies()[0]["reasoning"]["effort"], "minimal");
}

#[test]
fn no_reasoning_is_asked_for_when_no_effort_is_selected() {
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, request(opening())).outcome.expect("settles");

    let body = &script.bodies()[0];
    assert!(body.get("reasoning").is_none(), "{body}");
    assert!(body.get("include").is_none(), "{body}");
    assert!(body["tools"].is_array());
}

#[test]
fn an_output_limit_and_a_parallel_tool_preference_are_sent_when_the_turn_has_them() {
    let mut limited = request(opening());
    limited.options.max_output_tokens = Some(4096);
    limited.options.provider.parallel_tool_calls = Some(false);
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, limited).outcome.expect("settles");

    let body = &script.bodies()[0];
    assert_eq!(body["max_output_tokens"], 4096);
    assert_eq!(body["parallel_tool_calls"], false);
}

#[test]
fn choosing_no_tool_keeps_the_tool_list_and_says_none() {
    let mut none = request(opening());
    none.tool_choice = ToolChoice::None;
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, none).outcome.expect("settles");

    let body = &script.bodies()[0];
    assert_eq!(body["tools"][0]["name"], "read_file");
    assert_eq!(body["tool_choice"], "none");
}

#[test]
fn a_named_tool_choice_names_the_function() {
    let mut named = request(opening());
    named.tool_choice = ToolChoice::Named(ToolName::new("read_file").expect("tool"));
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, named).outcome.expect("settles");

    assert_eq!(
        script.bodies()[0]["tool_choice"],
        json!({"type": "function", "name": "read_file"})
    );
}

#[test]
fn a_turn_with_no_tools_sends_no_tool_fields() {
    let mut bare = request(opening());
    bare.tools.clear();
    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, bare).outcome.expect("settles");

    let body = &script.bodies()[0];
    assert!(body.get("tools").is_none(), "{body}");
    assert!(body.get("tool_choice").is_none(), "{body}");
}

#[test]
fn what_no_configured_protocol_can_send_is_refused_before_anything_is_sent() {
    for refused in [
        {
            let mut fast = request(opening());
            fast.options.provider.fast = true;
            fast
        },
        {
            let mut cached = request(opening());
            cached.options.provider.prompt_caching = true;
            cached
        },
    ] {
        let script = Script::default();
        let turn = run(&spec(), &script, refused);
        assert!(
            matches!(turn.outcome, Err(ProviderError::BadRequest(_))),
            "{:?}",
            turn.outcome.err()
        );
        assert!(script.sent().is_empty());
    }
}

#[test]
fn a_tool_turn_streams_reasoning_and_the_call_then_settles_with_its_replay() {
    for chunk in [1, 7, 4096] {
        let script = Script::default().reply(200, &[], tool_turn_wire(), chunk);
        let turn = run(&spec(), &script, with_effort(request(opening()), "high"));
        let completion = turn.outcome.expect("the turn settles");

        assert_eq!(
            turn.events,
            [
                StreamEvent::Reasoning("The config is in the root.".to_owned()),
                StreamEvent::ToolCallStarted {
                    id: ToolCallId::new("call_1").expect("id"),
                    name: ToolName::new("read_file").expect("tool"),
                },
                StreamEvent::ToolArguments {
                    id: ToolCallId::new("call_1").expect("id"),
                    chunk: "{\"path\":".to_owned(),
                },
                StreamEvent::ToolArguments {
                    id: ToolCallId::new("call_1").expect("id"),
                    chunk: "\"app.toml\"}".to_owned(),
                },
            ],
            "chunk size {chunk}"
        );
        assert_eq!(completion.finish_reason, Some(FinishReason::ToolCalls));
        assert_eq!(completion.tool_calls.len(), 1);
        assert_eq!(completion.tool_calls[0].id.as_str(), "call_1");
        assert_eq!(completion.tool_calls[0].arguments_json, r#"{"path":"app.toml"}"#);
        assert_eq!(completion.usage.input_tokens, Some(120));
        assert_eq!(completion.usage.output_tokens, Some(40));
        let state: Value =
            serde_json::from_str(completion.provider_state_json.as_deref().expect("replay")).expect("json");
        assert_eq!(state[0]["type"], "reasoning");
        assert_eq!(state[0]["encrypted_content"], "opaque-reasoning");
    }
}

#[test]
fn saved_reasoning_and_the_call_go_back_in_order_on_the_next_turn() {
    let completion = settled_tool_turn();
    let replay = saved_replay(&spec(), completion.provider_state_json.as_deref().expect("replay"));
    // The turn loop settles the replay through the configured projection.
    let settled = project_configured_replay(Some(&replay), &completion.tool_calls, true, true)
        .expect("projects")
        .expect("kept");
    assert_eq!(settled, replay);

    let script = Script::default().answering(200, text_turn_wire("debug is on"));
    let next = with_effort(request(after_tool_turn(Some(settled), &completion)), "high");
    let answer = run(&spec(), &script, next).outcome.expect("settles");
    assert_eq!(answer.content.as_deref(), Some("debug is on"));

    let body = &script.bodies()[0];
    assert_eq!(
        input_types(body),
        [
            "role:developer",
            "role:user",
            "reasoning",
            "function_call",
            "function_call_output"
        ]
    );
    let input = body["input"].as_array().expect("input");
    assert_eq!(input[2]["id"], "rs_1");
    assert_eq!(input[2]["encrypted_content"], "opaque-reasoning");
    assert_eq!(input[3]["call_id"], "call_1");
    assert_eq!(input[3]["name"], "read_file");
    assert_eq!(input[3]["arguments"], r#"{"path":"app.toml"}"#);
    assert_eq!(input[4]["call_id"], "call_1");
    assert_eq!(input[4]["output"], "debug = true");
    assert_eq!(body["reasoning"]["effort"], "high");
    assert!(body["tools"].is_array());
}

fn reasoning_item(id: Option<&str>, summary: &str, cipher: &str) -> Value {
    let mut item = json!({"type": "reasoning", "content": [],
                          "summary": [{"type": "summary_text", "text": summary}],
                          "encrypted_content": cipher});
    if let Some(id) = id {
        item["id"] = json!(id);
    }
    item
}

/// A tool turn the way a gateway that re-encrypts reasoning on every
/// serialization sends it: one reasoning item whose `output_item.done` and
/// `response.completed` copies carry different ciphertexts, with the extra
/// response fields such gateways add.
fn reencrypted_tool_turn_wire(done: &Value, terminal: &Value) -> String {
    let call = json!({"id": "fc_1", "type": "function_call", "call_id": "call_1",
                      "name": "read_file", "arguments": "{\"path\":\"app.toml\"}",
                      "status": "completed"});
    sse(&[
        json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}}),
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"id": "rs_1", "type": "reasoning", "content": [], "summary": [],
                        "encrypted_content": "cipher-when-added"}}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": done}),
        json!({"type": "response.output_item.added", "output_index": 1,
               "item": {"id": "fc_1", "type": "function_call", "call_id": "call_1",
                        "name": "read_file", "arguments": ""}}),
        json!({"type": "response.function_call_arguments.delta", "output_index": 1,
               "item_id": "fc_1", "delta": "{\"path\":\"app.toml\"}"}),
        json!({"type": "response.output_item.done", "output_index": 1, "item": call}),
        json!({"type": "response.completed",
               "response": {"id": "resp_1", "status": "completed",
                            "content_filters": [], "access_programs": [],
                            "output": [terminal, call],
                            "usage": {"input_tokens": 120, "output_tokens": 40}}}),
    ])
}

/// The reasoning item `rs_1`, identical in both copies but for a ciphertext
/// encrypted once for `output_item.done` and again for `response.completed`.
fn reencrypted_rs_1_wire() -> String {
    let summary = "The config is in the root.";
    reencrypted_tool_turn_wire(
        &reasoning_item(Some("rs_1"), summary, "cipher-when-done"),
        &reasoning_item(Some("rs_1"), summary, "cipher-when-completed"),
    )
}

#[test]
fn a_reencrypted_reasoning_item_with_the_same_identity_is_not_a_conflict() {
    let wire = reencrypted_rs_1_wire();
    for chunk in [1, 7, 4096] {
        let script = Script::default().reply(200, &[], wire.clone(), chunk);
        let completion = run(&spec(), &script, with_effort(request(opening()), "high"))
            .outcome
            .expect("the turn settles");

        assert_eq!(completion.finish_reason, Some(FinishReason::ToolCalls));
        assert_eq!(completion.tool_calls.len(), 1, "chunk size {chunk}");
        let state: Value =
            serde_json::from_str(completion.provider_state_json.as_deref().expect("replay")).expect("json");
        assert_eq!(state.as_array().expect("items").len(), 1, "{state}");
        assert_eq!(state[0]["id"], "rs_1");
        assert_eq!(state[0]["encrypted_content"], "cipher-when-completed");
    }
}

#[test]
fn the_terminal_ciphertext_of_a_reencrypted_item_is_the_one_sent_back() {
    let first = Script::default().answering(200, reencrypted_rs_1_wire());
    let completion = run(&spec(), &first, with_effort(request(opening()), "high"))
        .outcome
        .expect("the tool turn settles");
    let replay = saved_replay(&spec(), completion.provider_state_json.as_deref().expect("replay"));

    let script = Script::default().answering(200, text_turn_wire("debug is on"));
    let next = with_effort(request(after_tool_turn(Some(replay), &completion)), "high");
    run(&spec(), &script, next).outcome.expect("settles");

    let body = &script.bodies()[0];
    let input = body["input"].as_array().expect("input");
    assert_eq!(input[2]["type"], "reasoning");
    assert_eq!(input[2]["encrypted_content"], "cipher-when-completed");
    assert!(!body.to_string().contains("cipher-when-done"), "{body}");
}

#[test]
fn reasoning_copies_that_disagree_beyond_their_ciphertext_are_still_a_conflict() {
    let cases = [
        (
            "a different summary",
            reasoning_item(Some("rs_1"), "The config is in the root.", "cipher-a"),
            reasoning_item(Some("rs_1"), "The config is elsewhere.", "cipher-b"),
        ),
        (
            "a different id at the same index",
            reasoning_item(Some("rs_1"), "The config is in the root.", "cipher-a"),
            reasoning_item(Some("rs_2"), "The config is in the root.", "cipher-b"),
        ),
        (
            "no id to tie the copies together",
            reasoning_item(None, "The config is in the root.", "cipher-a"),
            reasoning_item(None, "The config is in the root.", "cipher-b"),
        ),
    ];
    for (case, done, terminal) in cases {
        let script = Script::default().answering(200, reencrypted_tool_turn_wire(&done, &terminal));
        let turn = run(&spec(), &script, with_effort(request(opening()), "high"));
        assert!(
            matches!(&turn.outcome, Err(ProviderError::Malformed(detail)) if detail.contains("reasoning conflict")),
            "{case}: {:?}",
            turn.outcome
        );
    }
}

#[test]
fn reasoning_saved_by_another_provider_is_not_sent() {
    let completion = settled_tool_turn();
    let mut elsewhere = spec();
    elsewhere.binding_identity = [3; 32];
    let foreign = saved_replay(&elsewhere, completion.provider_state_json.as_deref().expect("replay"));

    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, request(after_tool_turn(Some(foreign), &completion)))
        .outcome
        .expect("settles");

    assert_eq!(
        input_types(&script.bodies()[0]),
        ["role:developer", "role:user", "function_call", "function_call_output"]
    );
}

#[test]
fn reasoning_saved_for_another_model_is_not_sent() {
    let completion = settled_tool_turn();
    let mut replay = saved_replay(&spec(), completion.provider_state_json.as_deref().expect("replay"));
    replay.source.model = ModelId::new("gpt-other").expect("model");

    let script = Script::default().answering(200, text_turn_wire("done"));
    run(&spec(), &script, request(after_tool_turn(Some(replay), &completion)))
        .outcome
        .expect("settles");

    assert!(
        !input_types(&script.bodies()[0]).contains(&"reasoning".to_owned()),
        "{}",
        script.bodies()[0]
    );
}

#[test]
fn a_saved_document_in_another_grammar_is_never_sent_as_input_items() {
    let completion = settled_tool_turn();
    let chat_grammar = saved_replay(
        &spec(),
        r#"{"reasoning_details":[{"signature":"signed"}],"_tool_call_ids":["call_1"]}"#,
    );

    let script = Script::default().answering(200, text_turn_wire("done"));
    run(
        &spec(),
        &script,
        request(after_tool_turn(Some(chat_grammar), &completion)),
    )
    .outcome
    .expect("settles");

    let body = script.bodies()[0].to_string();
    assert!(!body.contains("reasoning_details"), "{body}");
    assert!(!body.contains("signed"), "{body}");
}

#[test]
fn a_saved_responses_turn_is_projected_in_its_own_grammar() {
    let parts = r#"[{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"x"},{"type":"message","offset":0,"length":4,"phase":"commentary"}]"#;
    let replay = saved_replay(&spec(), parts);
    let calls = [ToolCall::local(
        ToolCallId::new("call_1").expect("id"),
        ToolName::new("read_file").expect("tool"),
        "{}".to_owned(),
    )];

    assert_eq!(
        project_configured_replay(Some(&replay), &calls, true, true),
        Ok(Some(replay.clone()))
    );
    let reasoning_only = project_configured_replay(Some(&replay), &calls, false, true)
        .expect("projects")
        .expect("kept");
    assert_eq!(
        serde_json::from_str::<Value>(&reasoning_only.parts_json).expect("json"),
        json!([{"type":"reasoning","id":"rs_1","summary":[],"encrypted_content":"x"}])
    );
    assert_eq!(project_configured_replay(Some(&replay), &calls, false, false), Ok(None));
    // An item that is not a Responses item is never sent back, and the
    // document is not read under another grammar.
    let malformed = saved_replay(&spec(), r#"[{"type":"mystery"}]"#);
    assert_eq!(project_configured_replay(Some(&malformed), &[], false, true), Ok(None));
}

#[test]
fn a_failed_response_settles_the_turn_as_a_classified_provider_failure() {
    for (code, cause) in [
        ("server_error", None),
        ("capacity_exceeded", None),
        ("model_backend_error", None),
        ("model_backend_unavailable", None),
        ("upstream_error", None),
        ("overloaded", None),
        ("overloaded_error", None),
        ("service_unavailable", None),
        ("rate_limit_exceeded", Some(ProviderFailureCause::RateLimited)),
        ("rate_limit_error", Some(ProviderFailureCause::RateLimited)),
        ("invalid_prompt", Some(ProviderFailureCause::NonRetryable)),
    ] {
        let wire = sse(&[
            json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}}),
            json!({"type": "response.failed",
                   "response": {"id": "resp_1", "status": "failed",
                                "error": {"code": code, "message": "it broke"}}}),
        ]);
        let script = Script::default().answering(200, wire);
        let completion = run(&spec(), &script, request(opening()))
            .outcome
            .expect("a failed response is the provider's answer");

        assert_eq!(completion.finish_reason, Some(FinishReason::ProviderError), "{code}");
        assert_eq!(completion.provider_failure_cause, cause, "{code}");
        let detail = completion.provider_failure_detail.expect("a reason");
        assert!(detail.contains("it broke"), "{detail}");
    }
}

const OUT_OF_CREDITS: &str = "You have no credits remaining. Add credits to continue using the API.";

fn out_of_credits() -> serde_json::Value {
    json!({"type": "insufficient_quota", "code": "credit_balance_exhausted", "message": OUT_OF_CREDITS})
}

fn assert_out_of_credits_is_named(events: Vec<serde_json::Value>) {
    let mut wire = vec![json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}})];
    wire.extend(events);
    let script = Script::default().answering(200, sse(&wire));
    let completion = run(&spec(), &script, request(opening()))
        .outcome
        .expect("a failed response is the provider's answer");

    assert_eq!(completion.finish_reason, Some(FinishReason::ProviderError));
    assert_eq!(
        completion.provider_failure_cause,
        Some(ProviderFailureCause::QuotaExhausted)
    );
    let detail = completion.provider_failure_detail.expect("a reason");
    assert!(detail.contains("credit_balance_exhausted"), "{detail}");
    assert!(detail.contains("no credits remaining"), "{detail}");
}

#[test]
fn an_out_of_credits_failed_response_names_the_code_and_message() {
    assert_out_of_credits_is_named(vec![json!({"type": "response.failed",
        "response": {"id": "resp_1", "status": "failed", "error": out_of_credits()}})]);
}

#[test]
fn an_out_of_credits_failure_beside_the_response_is_still_named() {
    assert_out_of_credits_is_named(vec![json!({"type": "response.failed",
        "response": {"id": "resp_1", "status": "failed"}, "error": out_of_credits()})]);
}

#[test]
fn an_out_of_credits_error_event_with_a_wrapped_error_is_still_named() {
    assert_out_of_credits_is_named(vec![json!({"type": "error", "error": out_of_credits()})]);
}

#[test]
fn an_error_event_inside_the_stream_has_the_key_masked() {
    let wire = sse(&[
        json!({"type": "response.created", "response": {"id": "resp_1", "status": "in_progress"}}),
        json!({"type": "error", "code": "invalid_api_key",
               "message": format!("Incorrect API key provided: {KEY}.")}),
    ]);
    let script = Script::default().answering(200, wire);
    let completion = run(&spec(), &script, request(opening()))
        .outcome
        .expect("settles as a failure");

    assert_eq!(completion.finish_reason, Some(FinishReason::ProviderError));
    let detail = completion.provider_failure_detail.expect("a reason");
    assert!(!detail.contains(KEY), "{detail}");
    assert!(detail.contains("Incorrect API key provided"), "{detail}");
}

#[test]
fn a_key_the_model_writes_in_its_answer_is_left_as_written() {
    // Only failure reports are masked: an answer is the model's to give.
    let script = Script::default().answering(200, text_turn_wire(KEY));
    let completion = run(&spec(), &script, request(opening())).outcome.expect("settles");

    assert_eq!(completion.content.as_deref(), Some(KEY));
}

#[test]
fn a_refused_request_is_classified_by_its_status_with_the_key_masked() {
    let body = format!(
        r#"{{"error":{{"message":"Incorrect API key provided: {KEY}","type":"invalid_request_error","code":"invalid_api_key"}}}}"#
    );
    let script = Script::default().answering(401, body);
    let turn = run(&spec(), &script, request(opening()));

    let Err(ProviderError::Unauthorized(message)) = turn.outcome else {
        panic!("expected an authentication failure");
    };
    assert!(!message.contains(KEY), "{message}");
    assert!(message.contains("Incorrect API key provided"), "{message}");
    assert_eq!(script.sent().len(), 1);
}

#[test]
fn a_rate_limited_request_carries_the_wait_the_provider_named() {
    // A 429 paces every later request to its binding, process-wide: this
    // test gets a binding of its own so the others are not held behind it.
    let mut spec = spec();
    spec.binding_identity = [29; 32];
    let script = Script::default().reply(
        429,
        &[("retry-after", "7")],
        r#"{"error":{"message":"Rate limit reached","type":"requests","code":"rate_limit_exceeded"}}"#,
        usize::MAX,
    );
    let turn = run(&spec, &script, request(opening()));

    assert!(
        matches!(
            turn.outcome,
            Err(ProviderError::RateLimited {
                retry_after: Some(wait)
            }) if wait == Duration::from_secs(7)
        ),
        "{:?}",
        turn.outcome.err()
    );
}

#[test]
fn a_stream_that_closes_before_a_terminal_event_does_not_settle() {
    let wire = sse(&[
        json!({"type": "response.output_item.added", "output_index": 0,
               "item": {"id": "msg_1", "type": "message", "role": "assistant", "content": []}}),
        json!({"type": "response.output_text.delta", "output_index": 0, "content_index": 0,
               "item_id": "msg_1", "delta": "partial"}),
    ]);
    for wire in [wire.clone(), format!("{wire}data: [DONE]\n\n")] {
        let script = Script::default().answering(200, wire);
        let turn = run(&spec(), &script, request(opening()));

        assert!(
            matches!(
                &turn.outcome,
                Err(ProviderError::Transport { failure, .. })
                    if failure.cause == NetworkFailureCause::TransportInterrupted
                        && failure.delivery == Delivery::PossiblySent
            ),
            "{:?}",
            turn.outcome.err()
        );
    }
}

#[test]
fn a_sentinel_appended_by_a_proxy_after_the_last_event_is_ignored() {
    let wire = format!("{}data: [DONE]\n\n", text_turn_wire("done"));
    let script = Script::default().answering(200, wire);
    let completion = run(&spec(), &script, request(opening())).outcome.expect("settles");

    assert_eq!(completion.content.as_deref(), Some("done"));
}

#[test]
fn a_responses_model_reports_vision_only_when_declared() {
    let spec_without_images = spec();
    assert!(
        !bundle(&spec_without_images)
            .lookup_capabilities(MODEL)
            .features()
            .vision
    );
    assert!(!bundle(&spec_without_images).described_catalog()[0].has_vision);
    let mut spec = spec();
    spec.model_metadata[0].supports_vision = Some(true);
    let capabilities = bundle(&spec).lookup_capabilities(MODEL);

    assert!(capabilities.features().vision);
    let catalog = bundle(&spec).described_catalog();
    assert!(catalog[0].has_reasoning);
    assert!(catalog[0].has_vision);
    assert_eq!(catalog[0].reasoning_efforts.len(), 3);
    assert!(!catalog[0].has_explicit_caching);
}

#[test]
fn a_responses_model_receives_verified_images_on_the_prompt_that_owns_them() {
    use trogonai_harness_images::VerifiedSnapshot;

    let mut turn = request(opening());
    let snapshot = VerifiedSnapshot::from_admitted(b"png".to_vec(), "image/png");
    turn.images = VerifiedImages::attached_to(2, vec![snapshot]);
    let mut spec = spec();
    let script = Script::default().answering(200, text_turn_wire("ok"));
    assert!(run(&spec, &script, turn.clone()).outcome.is_err());
    assert!(script.sent().is_empty());

    spec.model_metadata[0].supports_vision = Some(true);
    run(&spec, &script, turn).outcome.expect("vision request");
    let body = &script.bodies()[0];
    assert_eq!(body["input"][0]["role"], "developer");
    assert_eq!(
        body["input"][1],
        json!({"role": "user", "content": [
            {"type":"input_text", "text":"Read the config."},
            {"type":"input_image", "image_url":"data:image/png;base64,cG5n", "detail":"auto"}
        ]})
    );
}

#[test]
fn a_responses_model_receives_tool_images_only_with_vision_enabled() {
    use trogonai_harness_types::{ToolImage, ToolResultMemory};

    let id = ToolCallId::new("call_image").expect("id");
    let name = ToolName::new("read_file").expect("tool");
    let memory = ToolResultMemory::inline(3, 3, false).carrying(vec![ToolImage {
        data: "cG5n".to_owned(),
        mime_type: "image/png".to_owned(),
    }]);
    let turn = request(vec![
        Message::user("read the image"),
        Message::assistant(None, vec![ToolCall::local(id.clone(), name.clone(), "{}".to_owned())]),
        Message::ToolResult {
            tool_call_id: id,
            tool_name: name,
            content: "png".to_owned(),
            status: ToolStatus::Success,
            memory: Some(memory),
            created_at: None,
        },
    ]);
    let mut spec = spec();
    let script = Script::default().answering(200, text_turn_wire("ok"));
    assert!(run(&spec, &script, turn.clone()).outcome.is_err());
    assert!(script.sent().is_empty());

    spec.model_metadata[0].supports_vision = Some(true);
    run(&spec, &script, turn).outcome.expect("vision request");
    let body = &script.bodies()[0];
    let result = body["input"].as_array().expect("input").last().expect("tool result");
    assert_eq!(
        result["output"],
        json!([
            {"type":"input_text", "text":"png"},
            {"type":"input_image", "image_url":"data:image/png;base64,cG5n", "detail":"auto"}
        ])
    );
}

#[test]
fn a_responses_provider_lists_its_models_only_when_its_definition_says_so() {
    assert!(!bundle(&spec()).lists_models());
    let mut listing = spec();
    listing.protocol = ConfiguredProtocol::OpenaiResponses { list_models: true };
    assert!(bundle(&listing).lists_models());

    let script = Script::default().answering(
        200,
        r#"{"object":"list","data":[{"id":"gpt-6.2","object":"model"},{"id":"gpt-next","object":"model"}]}"#,
    );
    let models = futures_executor::block_on(provider(&listing, &script).models()).expect("a model list");
    let ids: Vec<&str> = models.iter().map(ModelId::as_str).collect();
    assert_eq!(ids, ["gpt-6.2", "gpt-next"]);
    let sent = script.sent();
    assert_eq!(sent[0].url, "https://api.openai.com/v1/models");
    assert_eq!(
        header(&sent[0], "authorization"),
        Some(format!("Bearer {KEY}").as_str())
    );
}

#[test]
fn only_explicitly_imported_responses_calls_may_await_a_result() {
    let imported = ToolCallId::from_static("old");
    let live = ToolCallId::from_static("live");
    let name = ToolName::from_static("bash");
    let call = |id| Message::assistant(None, vec![ToolCall::local(id, name.clone(), "{}".into())]);
    let mut turn = request(vec![
        call(imported.clone()),
        call(live.clone()),
        Message::tool_result(live.clone(), name.clone(), "ok", ToolStatus::Success),
    ]);
    let script = Script::default()
        .answering(200, text_turn_wire("ok"))
        .answering(200, text_turn_wire("fixed"));
    assert!(run(&spec(), &script, turn.clone()).outcome.is_err());
    turn.options.provider.imported_calls = vec![live.clone()];
    assert!(run(&spec(), &script, turn.clone()).outcome.is_err());
    turn.options.provider.imported_calls = vec![imported.clone()];
    let mut unrelated = turn.clone();
    unrelated.messages.pop();
    assert!(run(&spec(), &script, unrelated).outcome.is_err());
    let mut duplicate = turn.clone();
    duplicate.messages.push(call(imported.clone()));
    assert!(run(&spec(), &script, duplicate).outcome.is_err());
    let mut mismatch = turn.clone();
    mismatch.messages.push(Message::tool_result(
        imported.clone(),
        ToolName::from_static("other"),
        "bad",
        ToolStatus::Error,
    ));
    assert!(run(&spec(), &script, mismatch).outcome.is_err());
    assert!(script.sent().is_empty());
    run(&spec(), &script, turn.clone())
        .outcome
        .expect("send detached history unchanged");
    turn.messages
        .push(Message::tool_result(imported, name, "no result", ToolStatus::Error));
    run(&spec(), &script, turn).outcome.expect("send repaired history");
    let bodies = script.bodies();
    assert_eq!(
        bodies[0]["input"].as_array().expect("input").len() + 1,
        bodies[1]["input"].as_array().expect("input").len()
    );
    assert_eq!(
        bodies[1]["input"].as_array().expect("input").last().expect("result")["call_id"],
        "old"
    );
}

mod presentation {
    use super::*;
    use trogonai_harness_contracts::provider::{
        ResponsesCacheFormat, ResponsesCacheKey, ResponsesInstructions, ResponsesMessages, ResponsesOutputLimit,
        ResponsesPresentation,
    };

    fn prepared() -> ProviderRequest {
        let mut turn = with_effort(request(opening()), "high");
        turn.options.max_output_tokens = Some(128_000);
        turn.options.provider.responses = ResponsesPresentation {
            instructions: ResponsesInstructions::TopLevel,
            messages: ResponsesMessages::Explicit,
            omit_tool_strict: true,
            implicit_auto_choice: true,
            omit_reasoning_summary: true,
            output_limit: ResponsesOutputLimit::OmitModelDefault,
            session_cache: Some(ResponsesCacheFormat::Compact),
            parallel_tool_calls: Some(true),
            include_empty_tools: true,
            replay_item_ids: false,
            developer_status: true,
        };
        turn.options.provider.prompt_cache_key = ResponsesCacheKey::new(&"a".repeat(32));
        turn
    }

    fn sent(spec: &ConfiguredProviderSpec, turn: ProviderRequest) -> Value {
        let script = Script::default().answering(200, text_turn_wire("done"));
        run(spec, &script, turn).outcome.expect("settles");
        script.bodies().remove(0)
    }

    #[test]
    fn only_an_unchanged_runtime_status_can_use_the_developer_role() {
        use trogonai_harness_types::context_note::{ContextNote, ContextNoteKind};
        use trogonai_harness_types::context_projection::project_with_statuses;

        let note = ContextNote {
            kind: ContextNoteKind::StepStatus,
            sources: Vec::new(),
            text: "[harness] turn 1 | context 8 tokens".to_owned(),
        };
        let mut raw = opening();
        raw.push(Message::user(note.render()));
        raw.push(Message::ContextNote { note: note.clone() });
        let mut turn = prepared();
        (turn.messages, _, turn.options.provider.statuses) = project_with_statuses(&raw, 2);
        let wire = sent(&spec(), turn.clone());
        assert_eq!(wire["input"][1]["role"], "user");
        assert_eq!(
            wire["input"][2],
            json!({
                "type":"message", "role":"developer", "content":[{"type":"input_text", "text":note.text}]
            })
        );

        turn.options.provider.responses.developer_status = false;
        assert_eq!(sent(&spec(), turn.clone())["input"][2]["role"], "user");
        turn.options.provider.responses.developer_status = true;
        *turn.messages.last_mut().expect("status carrier") = Message::user(format!("{} edited", note.render()));
        assert_eq!(sent(&spec(), turn.clone())["input"][2]["role"], "user");
        turn.options.provider.statuses = Default::default();
        *turn.messages.last_mut().expect("status carrier") = Message::user(note.render());
        assert_eq!(sent(&spec(), turn)["input"][2]["role"], "user");
    }

    #[test]
    fn explicit_messages_and_top_level_instructions_omit_defaults() {
        assert_eq!(
            sent(&spec(), prepared()),
            json!({
                "model": MODEL, "store": false, "stream": true,
                "instructions": "You are a careful engineer.\n\nThe project uses TOML.",
                "input": [{"type": "message", "role": "user",
                           "content": [{"type": "input_text", "text": "Read the config."}]}],
                "tools": [{"type": "function", "name": "read_file", "description": "Read a file",
                           "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}],
                "reasoning": {"effort": "high"}, "include": ["reasoning.encrypted_content"],
                "prompt_cache_key": "a".repeat(32), "parallel_tool_calls": true
            })
        );
    }

    #[test]
    fn implicit_tool_defaults_compose_with_developer_instructions_and_reasoning_summary() {
        let mut turn = with_effort(request(opening()), "medium");
        turn.options.provider.responses = ResponsesPresentation {
            implicit_auto_choice: true,
            omit_tool_strict: true,
            session_cache: Some(ResponsesCacheFormat::Hyphenated),
            replay_item_ids: true,
            ..Default::default()
        };
        let key = [
            "b".repeat(8),
            "b".repeat(4),
            "b".repeat(4),
            "b".repeat(4),
            "b".repeat(12),
        ]
        .join("-");
        turn.options.provider.prompt_cache_key = ResponsesCacheKey::new(&key);
        turn.options.max_output_tokens = Some(64_000);
        assert_eq!(
            sent(&spec(), turn),
            json!({
                "model": MODEL, "store": false, "stream": true,
                "input": [{"role":"developer", "content":"You are a careful engineer.\n\nThe project uses TOML."},
                          {"role": "user", "content": [{"type": "input_text", "text": "Read the config."}]}],
                "tools": [{"type": "function", "name": "read_file", "description": "Read a file",
                           "parameters": {"type": "object", "properties": {"path": {"type": "string"}}}}],
                "reasoning": {"effort": "medium", "summary": "auto"}, "include": ["reasoning.encrypted_content"],
                "prompt_cache_key": key, "max_output_tokens": 64_000
            })
        );
    }

    #[test]
    fn only_an_implicit_choice_and_known_model_default_can_be_omitted() {
        for (choice, expected) in [
            (ToolChoice::None, json!("none")),
            (ToolChoice::Required, json!("required")),
            (
                ToolChoice::Named(ToolName::new("read_file").expect("tool")),
                json!({"type":"function","name":"read_file"}),
            ),
        ] {
            let mut turn = prepared();
            turn.tool_choice = choice;
            turn.options.provider.parallel_tool_calls = Some(false);
            turn.options.max_output_tokens = Some(4096);
            let body = sent(&spec(), turn);
            assert_eq!(body["tool_choice"], expected);
            assert_eq!(body["parallel_tool_calls"], false);
            assert_eq!(body["max_output_tokens"], 4096);
        }
        let mut explicit = prepared();
        explicit.options.provider.responses.output_limit = ResponsesOutputLimit::Explicit;
        assert_eq!(sent(&spec(), explicit)["max_output_tokens"], 128_000);

        let mut unknown = spec();
        unknown.model_metadata[0].max_output_tokens = None;
        assert_eq!(sent(&unknown, prepared())["max_output_tokens"], 128_000);
    }

    #[test]
    fn an_empty_list_and_summary_budget_can_be_requested_together() {
        let mut turn = prepared();
        turn.tools.clear();
        turn.options.max_output_tokens = Some(16_384);
        let body = sent(&spec(), turn);
        assert_eq!(body["tools"], json!([]));
        assert_eq!(body["parallel_tool_calls"], true);
        assert_eq!(body["max_output_tokens"], 16_384);
        assert!(body.get("tool_choice").is_none());
    }

    #[test]
    fn cache_keys_are_bounded_opaque_and_explicitly_enabled() {
        for invalid in [
            "a".repeat(31),
            "a".repeat(33),
            "x".repeat(32),
            "-".repeat(36),
            " ".repeat(32),
        ] {
            assert!(ResponsesCacheKey::new(&invalid).is_none());
        }
        let mut turn = prepared();
        assert!(!format!("{:?}", turn.options.provider).contains(&"a".repeat(32)));
        turn.options.provider.responses.session_cache = Some(ResponsesCacheFormat::Hyphenated);
        assert!(sent(&spec(), turn.clone()).get("prompt_cache_key").is_none());
        turn.options.provider.responses.session_cache = None;
        assert!(sent(&spec(), turn).get("prompt_cache_key").is_none());
    }

    #[test]
    fn explicit_messages_keep_user_authority_and_leave_image_detail_and_assistant_status_implicit() {
        use trogonai_harness_images::VerifiedSnapshot;
        let mut turn = prepared();
        turn.images =
            VerifiedImages::attached_to(2, vec![VerifiedSnapshot::from_admitted(b"png".to_vec(), "image/png")]);
        turn.messages.push(Message::Assistant {
            content: Some("Done.".to_owned()),
            tool_calls: Vec::new(),
            provider_replay: None,
            standalone_response: false,
        });
        turn.messages.push(Message::user("[step 2]"));
        let mut model = spec();
        model.model_metadata[0].supports_vision = Some(true);
        let body = sent(&model, turn);
        assert_eq!(
            body["input"][0]["content"][1],
            json!({"type":"input_image", "image_url":"data:image/png;base64,cG5n"})
        );
        assert_eq!(
            body["input"][1],
            json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done.","annotations":[]}]})
        );
        assert_eq!(body["input"][2]["role"], "user");
    }

    #[test]
    fn same_route_replay_preserves_function_item_identity_separately_from_the_call_id() {
        let mut first = request(opening());
        first.options.provider.responses.replay_item_ids = true;
        let script = Script::default().answering(200, tool_turn_wire());
        let completion = run(&spec(), &script, first).outcome.expect("tool turn");
        let saved = saved_replay(&spec(), completion.provider_state_json.as_deref().expect("replay"));
        let mut next = request(after_tool_turn(Some(saved), &completion));
        next.options.provider.responses.replay_item_ids = true;
        let body = sent(&spec(), next.clone());
        assert_eq!(
            body["input"][3],
            json!({"type":"function_call","id":"fc_1","call_id":"call_1","status":"completed",
            "name":"read_file","arguments":r#"{"path":"app.toml"}"#})
        );
        assert_eq!(body["input"][4]["call_id"], "call_1");
        next.options.provider.responses.replay_item_ids = false;
        let ordinary = sent(&spec(), next);
        assert!(ordinary["input"][3].get("id").is_none());
        assert!(ordinary["input"][3].get("status").is_none());
    }

    #[test]
    fn same_route_replay_keeps_a_single_message_item_id_only_when_requested() {
        let mut first = request(opening());
        first.options.provider.responses.replay_item_ids = true;
        let script = Script::default().answering(200, text_turn_wire("Ready."));
        let completion = run(&spec(), &script, first.clone()).outcome.expect("text turn");
        let saved = saved_replay(&spec(), completion.provider_state_json.as_deref().expect("replay"));
        first.messages.push(Message::Assistant {
            content: completion.content,
            tool_calls: Vec::new(),
            provider_replay: Some(saved),
            standalone_response: false,
        });
        first.messages.push(Message::user("Next."));
        let body = sent(&spec(), first.clone());
        assert_eq!(body["input"][2]["id"], "msg_1");
        assert_eq!(body["input"][2]["status"], "completed");
        first.options.provider.responses.replay_item_ids = false;
        assert!(sent(&spec(), first)["input"][2].get("id").is_none());
    }

    #[test]
    fn replay_references_never_supply_another_call_or_change_its_arguments() {
        let completion = settled_tool_turn();
        let saved = saved_replay(
            &spec(),
            &json!([
                {"type":"function_call_id", "id":"fc_other", "call_id":"other"},
                {"type":"function_call_id", "id":"fc_actual", "call_id":"call_1", "name":"other", "arguments":"{}"}
            ])
            .to_string(),
        );
        let mut turn = request(after_tool_turn(Some(saved), &completion));
        turn.options.provider.responses.replay_item_ids = true;
        let body = sent(&spec(), turn);
        assert_eq!(
            input_types(&body),
            ["role:developer", "role:user", "function_call", "function_call_output"]
        );
        assert_eq!(body["input"][2]["id"], "fc_actual");
        assert_eq!(body["input"][2]["name"], "read_file");
        assert_eq!(body["input"][2]["arguments"], r#"{"path":"app.toml"}"#);
    }

    #[test]
    fn replay_rejects_duplicate_or_oversize_item_references_before_sending() {
        let completion = settled_tool_turn();
        let entry = json!({"type":"function_call_id", "id":"fc_1", "call_id":"call_1"});
        for references in [
            json!([entry, entry]),
            json!([{"type":"function_call_id","id":"f".repeat(1025),"call_id":"call_1"}]),
        ] {
            let saved = saved_replay(&spec(), &references.to_string());
            let mut turn = request(after_tool_turn(Some(saved), &completion));
            turn.options.provider.responses.replay_item_ids = true;
            let script = Script::default();
            assert!(run(&spec(), &script, turn).outcome.is_err());
            assert!(script.sent().is_empty());
        }
    }
}
