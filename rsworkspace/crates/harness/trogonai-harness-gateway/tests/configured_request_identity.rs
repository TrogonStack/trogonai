#![allow(clippy::expect_used)]
//! A configured provider is told which agent is asking and, when it asks for
//! one, which conversation a turn belongs to.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use serde_json::json;
use trogonai_harness_contracts::provider::{
    ProviderRequest, RequestOptions, StreamProvider, ToolChoice, VerifiedImages,
};
use trogonai_harness_gateway::{
    AnthropicMessagesOptions, ConfiguredAuth, ConfiguredProtocol, ConfiguredProviderSpec, ConfiguredStreamProvider,
    ConfiguredStreamTiming, SessionHeader, ToolChoiceMode, bundle,
};
use trogonai_harness_host::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{Credential, Message, ModelId, SessionId};

const SESSION: &str = "ses_conversation";
const MODEL: &str = "rust-model-a";

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

/// Answers every request with one body and keeps what was sent.
#[derive(Clone)]
struct Recording {
    body: String,
    sent: Arc<Mutex<Vec<HttpRequest>>>,
}

impl Recording {
    fn answering(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            sent: Arc::default(),
        }
    }

    fn only(&self) -> HttpRequest {
        let sent = self.sent.lock().expect("sent");
        assert_eq!(sent.len(), 1, "one request");
        sent[0].clone()
    }
}

#[async_trait]
impl HttpTransport for Recording {
    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, HttpError> {
        self.sent.lock().expect("sent").push(request);
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter([Ok(Bytes::from(self.body.clone()))])),
        })
    }
}

fn chat_spec(session_header: Option<&str>) -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        id: "router".to_owned(),
        base_url: "https://router.example.com/v1".to_owned(),
        auth: ConfiguredAuth::Bearer,
        protocol: ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: trogonai_harness_gateway::SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Omit,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: None,
        binding_identity: [3; 32],
        model_metadata: Vec::new(),
        min_request_interval: None,
        session_header: session_header.map(|name| SessionHeader::new(name).expect("a header")),
    }
}

fn messages_spec(session_header: Option<&str>) -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        protocol: ConfiguredProtocol::AnthropicMessages(AnthropicMessagesOptions::default()),
        binding_identity: [4; 32],
        ..chat_spec(session_header)
    }
}

fn chat_answer() -> String {
    "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"}}]}\n\n\
     data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n\
     data: [DONE]\n\n"
        .to_owned()
}

fn messages_answer() -> String {
    [
        json!({"type": "message_start", "message": {"id": "msg_01", "model": MODEL,
            "content": [], "usage": {"input_tokens": 1, "output_tokens": 0}}}),
        json!({"type": "content_block_start", "index": 0,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": 0,
            "delta": {"type": "text_delta", "text": "hi"}}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"},
            "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ]
    .iter()
    .map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().expect("type")))
    .collect()
}

fn provider(spec: &ConfiguredProviderSpec, transport: &Recording) -> ConfiguredStreamProvider<Recording> {
    ConfiguredStreamProvider::new(
        bundle(spec),
        transport.clone(),
        Some(Credential::new("router-key").expect("credential")),
        ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer)),
    )
}

fn turn(provider: &ConfiguredStreamProvider<Recording>) {
    let request = ProviderRequest {
        model: ModelId::new(MODEL).expect("model"),
        messages: vec![Message::user("hello")],
        tools: Vec::new(),
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: VerifiedImages::none(),
    };
    futures_executor::block_on(async {
        let mut events = provider.stream(request).await.expect("the turn opens");
        while let Some(event) = events.next().await {
            event.expect("the turn streams");
        }
    });
}

fn header<'a>(request: &'a HttpRequest, name: &str) -> Option<&'a str> {
    request.headers.get(name).map(String::as_str)
}

fn session() -> SessionId {
    SessionId::new(SESSION).expect("a session id")
}

fn agent() -> String {
    format!("trogonai/{}", env!("CARGO_PKG_VERSION"))
}

#[test]
fn a_configured_chat_request_names_the_agent() {
    let transport = Recording::answering(chat_answer());
    turn(&provider(&chat_spec(None), &transport));
    assert_eq!(header(&transport.only(), "user-agent"), Some(agent().as_str()));
}

#[test]
fn a_configured_messages_request_names_the_agent() {
    let transport = Recording::answering(messages_answer());
    turn(&provider(&messages_spec(None), &transport));
    assert_eq!(header(&transport.only(), "user-agent"), Some(agent().as_str()));
}

#[test]
fn a_provider_naming_a_session_header_receives_the_conversation_id() {
    for (spec, answer) in [
        (chat_spec(Some("x-opencode-session")), chat_answer()),
        (messages_spec(Some("x-opencode-session")), messages_answer()),
    ] {
        let transport = Recording::answering(answer);
        turn(&provider(&spec, &transport).in_session(&session()));
        assert_eq!(
            header(&transport.only(), "x-opencode-session"),
            Some(SESSION),
            "{:?}",
            spec.protocol
        );
    }
}

#[test]
fn no_session_header_is_sent_unless_the_provider_names_one() {
    let transport = Recording::answering(chat_answer());
    turn(&provider(&chat_spec(None), &transport).in_session(&session()));
    let sent = transport.only();
    assert!(
        sent.headers.values().all(|value| value != SESSION),
        "the conversation id reached a provider that did not ask for it: {:?}",
        sent.headers
    );
}

#[test]
fn a_provider_naming_a_session_header_sends_none_outside_a_conversation() {
    let transport = Recording::answering(chat_answer());
    turn(&provider(&chat_spec(Some("x-opencode-session")), &transport));
    assert_eq!(header(&transport.only(), "x-opencode-session"), None);
}

#[test]
fn listing_models_names_the_agent_and_sends_no_session_header() {
    let transport = Recording::answering(
        json!({"data": [{"id": MODEL, "display_name": "Model A"}], "has_more": false}).to_string(),
    );
    let provider = provider(&messages_spec(Some("x-opencode-session")), &transport).in_session(&session());
    futures_executor::block_on(provider.models()).expect("the provider lists its models");
    let sent = transport.only();
    assert_eq!(header(&sent, "user-agent"), Some(agent().as_str()));
    assert_eq!(header(&sent, "x-opencode-session"), None);
}
