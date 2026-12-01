//! A chat-completions tool slip reaches the tool loop instead of failing the turn.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{ProviderRequest, RequestOptions, StreamEvent, StreamProvider, ToolChoice};
use trogonai_harness_contracts::tool::{ToolRisk, ToolSpec};
use trogonai_harness_gateway::{
    ConfiguredAuth, ConfiguredProviderSpec, ConfiguredStreamProvider, ConfiguredStreamTiming, ToolChoiceMode, bundle,
};
use trogonai_harness_host::Timer;
use trogonai_harness_host::http::{HttpError, HttpRequest, HttpResponse, HttpTransport};
use trogonai_harness_host::memory::FixedClock;
use trogonai_harness_types::{Message, ModelId, ToolName};

struct PendingTimer;

#[async_trait]
impl Timer for PendingTimer {
    async fn sleep(&self, _: Duration) {
        futures_util::future::pending().await
    }
}

#[derive(Clone)]
struct ScriptedTransport(Bytes);

#[async_trait]
impl HttpTransport for ScriptedTransport {
    async fn send(&self, _: HttpRequest) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            headers: BTreeMap::new(),
            body: Box::pin(futures_util::stream::iter([Ok(self.0.clone())])),
        })
    }
}

fn spec() -> ConfiguredProviderSpec {
    ConfiguredProviderSpec {
        unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
        min_request_interval: None,
        session_header: None,
        id: "local".to_owned(),
        base_url: "http://localhost:1234/v1".to_owned(),
        auth: ConfiguredAuth::None,
        protocol: trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
            system_messages: trogonai_harness_gateway::SystemMessages::Separate,
            reasoning_effort: None,
            tool_choice_mode: ToolChoiceMode::Send,
            fallback_models: Vec::new(),
            list_models: false,
        },
        reviewer_model: None,
        binding_identity: [1; 32],
        model_metadata: Vec::new(),
    }
}

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("model").expect("model"),
        messages: vec![Message::user("hello")],
        tools: vec![ToolSpec {
            name: ToolName::new("read_file").expect("tool"),
            description: "Read".to_owned(),
            input_schema: serde_json::json!({"type":"object"}),
            risk: ToolRisk::ReadOnly,
            permission_target: Default::default(),
        }],
        selected_dynamic: Vec::new(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

fn wire(name: &str, arguments: &str) -> String {
    let call = serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[
        {"index":0,"id":"q-call","type":"function","function":{"name":name,"arguments":arguments}}
    ]}}]});
    format!(
        "data: {call}\n\ndata: {{\"choices\":[{{\"index\":0,\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn finished_call(name: &str, arguments: &str) -> (String, String) {
    let transport = ScriptedTransport(Bytes::from(wire(name, arguments)));
    let timing = ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(PendingTimer));
    let provider = ConfiguredStreamProvider::new(bundle(&spec()), transport, None, timing);
    let mut events = futures_executor::block_on(provider.stream(request())).expect("accepted");
    futures_executor::block_on(async move {
        while let Some(event) = events.next().await {
            if let StreamEvent::Finished(completion) = event.expect("the turn must not fail") {
                let call = completion.tool_calls.into_iter().next().expect("call");
                return (call.name.as_str().to_owned(), call.arguments_json);
            }
        }
        panic!("stream ended without a completion");
    })
}

#[test]
fn an_unadvertised_tool_name_reaches_the_tool_loop() {
    let (name, arguments) = finished_call("missing_tool", "{}");
    assert_eq!(name, "missing_tool");
    assert_eq!(arguments, "{}");
}

#[test]
fn non_object_arguments_reach_the_tool_loop_as_sent() {
    for arguments in ["", "{", "[]", "null", "3", "{}junk", r#"{"a":1,"a":2}"#] {
        let (name, sent) = finished_call("read_file", arguments);
        assert_eq!(name, "read_file", "{arguments:?}");
        assert_eq!(sent, arguments);
    }
}
