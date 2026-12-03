//! Cross-implementation conformance for the configured stream protocols.
//!
//! The SSE fixtures under `tests/fixtures/conformance` are synthetic streams
//! that were also fed, byte for byte, through another agent's provider
//! adapters to compare how each implementation settles them. Here they go
//! through the configured provider the way a turn drives it: real encoder,
//! real reducer, scripted HTTP delivered in small chunks so events split
//! across reads.
//!
//! `trogonai_expected.json` pins the normalized outcome of every fixture. Set
//! `CONFORMANCE_PRINT=1` to print the current normalization when a change to
//! it is intended.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::{Value, json};
use trogon_std::env::{ReadEnv, SystemEnv};
use trogonai_harness_contracts::provider::{
    ProviderError, ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice, VerifiedImages,
};
use trogonai_harness_contracts::tool::{ToolRisk, ToolSpec};
use trogonai_harness_gateway::{
    AnthropicMessagesOptions, ConfiguredAuth, ConfiguredModelMetadata, ConfiguredProtocol, ConfiguredProviderSpec,
    ConfiguredStreamProvider, ConfiguredStreamTiming, SystemMessages, ToolChoiceMode, bundle,
};
use trogonai_harness_host::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::completion::{Disposition, ProviderCompletion, ProviderFailureCause};
use trogonai_harness_types::turn::FinishReason;
use trogonai_harness_types::{Credential, Message, ModelId, ToolName};

const MODEL: &str = "test-model";
const KEY: &str = "conformance-fixture-key";

const ANTHROPIC: &str = "anthropic";
const RESPONSES: &str = "openai-responses";
const CHAT: &str = "openai-chat";

macro_rules! fixture {
    ($name:literal, $protocol:expr) => {
        (
            $name,
            $protocol,
            include_bytes!(concat!("fixtures/conformance/", $name, ".sse")).as_slice(),
        )
    };
}

/// Every fixture, the protocol it speaks, and its bytes.
const FIXTURES: &[(&str, &str, &[u8])] = &[
    fixture!("anthropic_tool_turn", ANTHROPIC),
    fixture!("anthropic_parallel_tools_unicode", ANTHROPIC),
    fixture!("anthropic_max_tokens", ANTHROPIC),
    fixture!("anthropic_refusal", ANTHROPIC),
    fixture!("anthropic_redacted_thinking", ANTHROPIC),
    fixture!("anthropic_midstream_error", ANTHROPIC),
    fixture!("anthropic_truncated", ANTHROPIC),
    fixture!("responses_tool_turn", RESPONSES),
    fixture!("responses_text_stop", RESPONSES),
    fixture!("responses_incomplete_max_tokens", RESPONSES),
    fixture!("responses_incomplete_content_filter", RESPONSES),
    fixture!("responses_failed", RESPONSES),
    fixture!("responses_truncated", RESPONSES),
    fixture!("chat_tool_turn", CHAT),
    fixture!("chat_length", CHAT),
    fixture!("chat_content_filter", CHAT),
    fixture!("chat_truncated", CHAT),
];

const PINNED: &str = include_str!("fixtures/conformance/trogonai_expected.json");

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

/// Answers the one request with a fixed SSE body, 13 bytes at a time.
#[derive(Clone)]
struct Fixed(Arc<Mutex<Option<Vec<u8>>>>);

#[async_trait]
impl HttpTransport for Fixed {
    async fn send(&self, _request: HttpRequest) -> Result<HttpResponse, HttpError> {
        let body = self.0.lock().expect("body").take().expect("one request");
        let chunks: Vec<Result<Bytes, HttpError>> =
            body.chunks(13).map(|piece| Ok(Bytes::copy_from_slice(piece))).collect();
        let mut headers = BTreeMap::new();
        headers.insert("content-type".to_owned(), "text/event-stream".to_owned());
        Ok(HttpResponse {
            status: 200,
            headers,
            body: Box::pin(futures_util::stream::iter(chunks)),
        })
    }
}

fn spec(protocol: &str) -> ConfiguredProviderSpec {
    let (id, auth, protocol) = match protocol {
        ANTHROPIC => (
            "anthropic",
            ConfiguredAuth::ApiKeyHeader,
            ConfiguredProtocol::AnthropicMessages(AnthropicMessagesOptions::default()),
        ),
        RESPONSES => (
            "openai",
            ConfiguredAuth::Bearer,
            ConfiguredProtocol::OpenaiResponses { list_models: false },
        ),
        CHAT => (
            "compatible",
            ConfiguredAuth::Bearer,
            ConfiguredProtocol::OpenaiChatCompletions {
                tool_choice_mode: ToolChoiceMode::Send,
                system_messages: SystemMessages::Separate,
                reasoning_effort: None,
                fallback_models: Vec::new(),
                list_models: false,
            },
        ),
        other => panic!("unknown protocol {other}"),
    };
    ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: id.to_owned(),
        base_url: "https://upstream.test/v1".to_owned(),
        auth,
        protocol,
        reviewer_model: None,
        binding_identity: [3; 32],
        model_metadata: vec![ConfiguredModelMetadata {
            id: MODEL.to_owned(),
            supports_vision: Some(true),
            supports_tool_use: Some(true),
            ..Default::default()
        }],
    }
}

fn tool(name: &str) -> ToolSpec {
    ToolSpec {
        name: ToolName::new(name).expect("tool"),
        description: name.to_owned(),
        input_schema: json!({"type": "object"}),
        risk: ToolRisk::ReadOnly,
        permission_target: Default::default(),
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new(MODEL).expect("model"),
        messages: vec![Message::user("Read the config.")],
        tools: vec![tool("read_file"), tool("grep")],
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    }
}

type Outcome = Result<ProviderCompletion, ProviderError>;

fn run(protocol: &str, body: &[u8]) -> (Vec<StreamEvent>, Outcome) {
    let provider = ConfiguredStreamProvider::new(
        bundle(&spec(protocol)),
        Fixed(Arc::new(Mutex::new(Some(body.to_vec())))),
        Some(Credential::new(KEY).expect("credential")),
        ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer)),
    );
    futures_executor::block_on(async move {
        let mut stream = match provider.stream(request()).await {
            Ok(stream) => stream,
            Err(error) => return (Vec::new(), Err(error)),
        };
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            match event {
                Ok(StreamEvent::Finished(completion)) => return (events, Ok(*completion)),
                Ok(event) => events.push(event),
                Err(error) => return (events, Err(error)),
            }
        }
        panic!("the stream ended without settling or failing");
    })
}

fn fixture(name: &str) -> (&'static str, &'static [u8]) {
    FIXTURES
        .iter()
        .find(|(candidate, _, _)| *candidate == name)
        .map(|(_, protocol, body)| (*protocol, *body))
        .unwrap_or_else(|| panic!("no fixture {name}"))
}

fn settle(name: &str) -> Outcome {
    let (protocol, body) = fixture(name);
    run(protocol, body).1
}

fn normalize(protocol: &str, events: &[StreamEvent], outcome: &Outcome) -> Value {
    let joined = |pick: fn(&StreamEvent) -> Option<&str>| {
        let text: String = events.iter().filter_map(pick).collect();
        if text.is_empty() {
            Value::Null
        } else {
            Value::String(text)
        }
    };
    let streamed_text = joined(|event| match event {
        StreamEvent::Content(text) => Some(text.as_str()),
        _ => None,
    });
    let reasoning = joined(|event| match event {
        StreamEvent::Reasoning(text) => Some(text.as_str()),
        _ => None,
    });
    match outcome {
        Ok(c) => json!({
            "protocol": protocol,
            "text": c.content,
            "streamed_text": streamed_text,
            "reasoning": reasoning,
            "replay_state": c.provider_state_json.is_some(),
            "tool_calls": c.tool_calls.iter().map(|t| json!({
                "id": t.id.as_str(),
                "name": t.name.as_str(),
                "arguments": serde_json::from_str::<Value>(&t.arguments_json)
                    .unwrap_or_else(|_| Value::String(t.arguments_json.clone())),
            })).collect::<Vec<_>>(),
            "stop": c.finish_reason.map(|f| format!("{f:?}")),
            "failure_cause": c.provider_failure_cause.map(|f| format!("{f:?}")),
            "failure_detail": c.provider_failure_detail,
            "usage": {
                "input": c.usage.input_tokens,
                "output": c.usage.output_tokens,
                "cache_read": c.usage.cache_read_tokens,
                "cache_write": c.usage.cache_write_tokens,
                "reasoning": c.usage.reasoning_tokens,
                "charged_micros": c.usage.charged_micros,
            },
        }),
        Err(error) => json!({
            "protocol": protocol,
            "streamed_text": streamed_text,
            "reasoning": reasoning,
            "error": error.to_string(),
        }),
    }
}

#[test]
fn every_conformance_fixture_settles_to_its_pinned_outcome() {
    let actual: BTreeMap<&str, Value> = FIXTURES
        .iter()
        .map(|(name, protocol, body)| {
            let (events, outcome) = run(protocol, body);
            (*name, normalize(protocol, &events, &outcome))
        })
        .collect();
    if SystemEnv.var_os("CONFORMANCE_PRINT").is_some() {
        println!("{}", serde_json::to_string_pretty(&actual).expect("json") + "\n");
    }
    let pinned: BTreeMap<String, Value> = serde_json::from_str(PINNED).expect("pinned json");
    assert_eq!(
        pinned.keys().map(String::as_str).collect::<Vec<_>>(),
        actual.keys().copied().collect::<Vec<_>>(),
        "every fixture is pinned and every pin has a fixture"
    );
    for (name, value) in &actual {
        assert_eq!(Some(value), pinned.get(*name), "fixture {name}");
    }
}

#[test]
fn the_tool_turn_fixtures_yield_the_same_calls_and_usage_on_every_protocol() {
    for name in ["anthropic_tool_turn", "responses_tool_turn", "chat_tool_turn"] {
        let turn = settle(name).expect(name);
        assert_eq!(turn.finish_reason, Some(FinishReason::ToolCalls), "{name}");
        assert_eq!(turn.tool_calls[0].name.as_str(), "read_file", "{name}");
        assert_eq!(
            serde_json::from_str::<Value>(&turn.tool_calls[0].arguments_json).expect("json"),
            json!({"path": "app.toml"}),
            "{name}"
        );
        // Input counts the whole prompt, cached tokens included.
        assert_eq!(turn.usage.input_tokens, Some(3210), "{name}");
        assert_eq!(turn.usage.cache_read_tokens, Some(3000), "{name}");
        assert_eq!(turn.usage.output_tokens, Some(42), "{name}");
    }
}

/// An Anthropic stream cut off before `message_start` reported any usage.
const ANTHROPIC_CUT_BEFORE_USAGE: &[u8] = b"event: message_start\n\
data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_01\",\"type\":\"message\",\"role\":\"assistant\",\"content\":[]}}\n\n\
event: content_block_start\n\
data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n\
event: content_block_delta\n\
data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Partial\"}}\n\n";

#[test]
fn a_stream_that_closes_early_names_its_own_protocol() {
    let (_, responses) = fixture("responses_truncated");
    let (_, chat) = fixture("chat_truncated");
    for (protocol, body, own, others) in [
        (
            ANTHROPIC,
            ANTHROPIC_CUT_BEFORE_USAGE,
            "anthropic messages stream ended before completion",
            ["chat completions", "responses"],
        ),
        (
            RESPONSES,
            responses,
            "responses stream ended before completion",
            ["chat completions", "anthropic"],
        ),
        (
            CHAT,
            chat,
            "chat completions stream ended before completion",
            ["anthropic", "responses"],
        ),
    ] {
        let (_, outcome) = run(protocol, body);
        // A cut connection may have been served, so it is an interruption
        // the provider's unknown-outcome policy decides on, not a bad answer.
        let Err(ProviderError::Transport {
            message: detail,
            failure,
        }) = outcome
        else {
            panic!("{protocol}: expected an incomplete stream, got {outcome:?}");
        };
        assert!(!failure.is_retry_safe(), "{protocol}: {failure:?}");
        assert_eq!(detail, own, "{protocol}");
        for other in others {
            assert!(!detail.contains(other), "{protocol}: {detail}");
        }
    }
}

#[test]
fn an_anthropic_stream_that_fails_after_message_start_keeps_the_usage_it_reported() {
    let turn =
        settle("anthropic_midstream_error").expect("a failure after billed tokens settles so the tokens are counted");

    assert_eq!(turn.disposition(), Disposition::ProviderFailure);
    assert_eq!(turn.finish_reason, Some(FinishReason::ProviderError));
    // An overload is the provider's trouble, and asking again may work.
    assert_eq!(turn.provider_failure_cause, None);
    assert_eq!(turn.provider_failure_detail.as_deref(), Some("Overloaded"));
    assert_eq!(turn.usage.input_tokens, Some(3210));
    assert_eq!(turn.usage.output_tokens, Some(1));
    assert_eq!(turn.usage.cache_read_tokens, Some(3000));
    assert_eq!(turn.usage.cache_write_tokens, Some(200));
    assert!(turn.tool_calls.is_empty());
    assert!(turn.provider_state_json.is_none());
}

#[test]
fn an_anthropic_stream_cut_off_after_message_start_keeps_the_usage_it_reported() {
    let turn =
        settle("anthropic_truncated").expect("a cut-off stream after billed tokens settles so the tokens are counted");

    assert_eq!(turn.disposition(), Disposition::Interrupted);
    assert_eq!(turn.finish_reason, None);
    assert_eq!(
        turn.provider_failure_detail.as_deref(),
        Some("anthropic messages stream ended before completion")
    );
    assert_eq!(turn.usage.input_tokens, Some(3210));
    assert_eq!(turn.usage.output_tokens, Some(1));
    assert!(turn.tool_calls.is_empty());
    assert!(turn.provider_state_json.is_none());
}

#[test]
fn a_tool_call_cut_off_mid_stream_is_never_settled_as_one_to_run() {
    let wire = format!(
        "{}event: content_block_start\n\
         data: {{\"type\":\"content_block_start\",\"index\":1,\"content_block\":{{\"type\":\"tool_use\",\"id\":\"toolu_1\",\"name\":\"read_file\",\"input\":{{}}}}}}\n\n\
         event: content_block_delta\n\
         data: {{\"type\":\"content_block_delta\",\"index\":1,\"delta\":{{\"type\":\"input_json_delta\",\"partial_json\":\"{{\\\"path\\\"\"}}}}\n\n",
        std::str::from_utf8(fixture("anthropic_truncated").1).expect("utf-8")
    );
    let turn = run(ANTHROPIC, wire.as_bytes()).1.expect("settles");

    assert_eq!(turn.disposition(), Disposition::Interrupted);
    assert!(turn.tool_calls.is_empty());
    assert!(turn.usage.is_reported());
}

#[test]
fn a_chat_stream_that_fails_after_reporting_usage_keeps_it() {
    let wire = concat!(
        "data: {\"id\":\"c-1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Par\"},\"finish_reason\":null}],",
        "\"usage\":{\"prompt_tokens\":20,\"completion_tokens\":1}}\n\n",
        "data: {\"error\":{\"code\":503,\"message\":\"upstream overloaded\"}}\n\n",
    );
    let turn = run(CHAT, wire.as_bytes()).1.expect("settles with its usage");

    assert_eq!(turn.finish_reason, Some(FinishReason::ProviderError));
    assert_eq!(turn.provider_failure_cause, None);
    assert_eq!(turn.provider_failure_detail.as_deref(), Some("upstream overloaded"));
    assert_eq!(turn.usage.input_tokens, Some(20));
    assert_eq!(turn.usage.output_tokens, Some(1));
}

#[test]
fn a_stream_failure_before_any_usage_is_still_the_error_it_was() {
    let wire = concat!(
        "data: {\"id\":\"c-1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"Par\"},\"finish_reason\":null}]}\n\n",
        "data: {\"error\":{\"code\":503,\"message\":\"upstream overloaded\"}}\n\n",
    );
    let (_, outcome) = run(CHAT, wire.as_bytes());

    assert!(
        matches!(&outcome, Err(ProviderError::Upstream { message, .. }) if message == "upstream overloaded"),
        "{outcome:?}"
    );
}

#[test]
fn a_rejection_inside_a_stream_stays_an_error_the_turn_loop_can_act_on() {
    // The turn loop answers a rejected request by shrinking or compacting it,
    // which it can only do from the error, so usage does not change its shape.
    let (_, start) = fixture("anthropic_truncated");
    let wire = format!(
        "{}event: error\n\
         data: {{\"type\":\"error\",\"error\":{{\"type\":\"invalid_request_error\",\"message\":\"prompt is too long\"}}}}\n\n",
        std::str::from_utf8(start).expect("utf-8")
    );
    let (_, outcome) = run(ANTHROPIC, wire.as_bytes());

    assert!(
        matches!(&outcome, Err(ProviderError::BadRequest(detail)) if detail == "prompt is too long"),
        "{outcome:?}"
    );
}

#[test]
fn a_failure_detail_settled_with_usage_has_the_credential_masked() {
    let (_, start) = fixture("anthropic_truncated");
    let wire = format!(
        "{}event: error\n\
         data: {{\"type\":\"error\",\"error\":{{\"type\":\"overloaded_error\",\"message\":\"busy, key {KEY}\"}}}}\n\n",
        std::str::from_utf8(start).expect("utf-8")
    );
    let turn = run(ANTHROPIC, wire.as_bytes()).1.expect("settles");

    let detail = turn.provider_failure_detail.expect("a detail");
    assert!(!detail.contains(KEY), "{detail}");
    assert!(detail.starts_with("busy, key "), "{detail}");
}

#[test]
fn a_chat_content_filter_settles_like_an_anthropic_refusal() {
    let chat = settle("chat_content_filter").expect("a filter is the provider's answer");
    let anthropic = settle("anthropic_refusal").expect("a refusal is the provider's answer");

    for (name, turn) in [("chat", &chat), ("anthropic", &anthropic)] {
        assert_eq!(turn.finish_reason, Some(FinishReason::ContentFilter), "{name}");
        assert_eq!(
            turn.provider_failure_cause,
            Some(ProviderFailureCause::NonRetryable),
            "{name}"
        );
        assert!(turn.tool_calls.is_empty(), "{name}");
        assert!(turn.provider_state_json.is_none(), "{name}");
    }
    assert_eq!(
        chat.provider_failure_detail.as_deref(),
        Some("The provider declined this request (content_filter).")
    );
    assert_eq!(chat.content.as_deref(), Some("I"));
    assert_eq!(chat.usage.input_tokens, Some(20));
    assert_eq!(chat.usage.output_tokens, Some(1));
}

#[test]
fn a_chat_content_filter_never_settles_a_tool_call_to_run() {
    let wire = concat!(
        "data: {\"id\":\"c-1\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"tool_calls\":[{\"index\":0,\"id\":\"call_1\",\"type\":\"function\",\"function\":{\"name\":\"read_file\",\"arguments\":\"{}\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"c-1\",\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"content_filter\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let turn = run(CHAT, wire.as_bytes()).1.expect("settles as filtered");

    assert_eq!(turn.finish_reason, Some(FinishReason::ContentFilter));
    assert!(turn.tool_calls.is_empty());
}

#[test]
fn a_responses_content_filter_settles_like_an_anthropic_refusal() {
    let turn = settle("responses_incomplete_content_filter").expect("settles");

    assert_eq!(turn.finish_reason, Some(FinishReason::ContentFilter));
    assert_eq!(turn.provider_failure_cause, Some(ProviderFailureCause::NonRetryable));
    assert_eq!(
        turn.provider_failure_detail.as_deref(),
        Some("The provider declined this request (content_filter).")
    );
    assert_eq!(turn.usage.input_tokens, Some(20));
}
