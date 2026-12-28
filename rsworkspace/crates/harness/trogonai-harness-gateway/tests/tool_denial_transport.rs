#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Denied tool results retain their refusal while attachments stay off provider transports.

use std::sync::Arc;

use futures_executor::block_on;
use serde_json::{Value, json};
use trogonai_harness_contracts::failure::PermissionDenied;
use trogonai_harness_contracts::permission::DenialReason;
use trogonai_harness_contracts::provider::{ProviderRequest, StreamProvider, VerifiedImages};
use trogonai_harness_gateway::{
    CodexStreamProvider, ConfiguredAuth, ConfiguredModelMetadata, ConfiguredProviderSpec, ConfiguredStreamProvider,
    ConfiguredStreamTiming, GatewayProvider, GrokStreamProvider, ToolChoiceMode, bundle,
};
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::{
    Credential, CredentialSource, Message, ModelId, ToolCall, ToolCallId, ToolImage, ToolName, ToolOutputFragment,
    ToolResultMemory, ToolStatus, ToolStructuredContent,
};

const IMAGE: &str = "cHJpdmF0ZS1kZW5pZWQtaW1hZ2U=";
const FRAGMENT: &str = "withheld_structured_result";

#[derive(Clone, Copy, Debug)]
enum Route {
    Gateway,
    Codex,
    Grok,
    Chat,
}

struct NoDeadline;
#[async_trait::async_trait]
impl trogonai_harness_host::Timer for NoDeadline {
    async fn sleep(&self, _: std::time::Duration) {
        std::future::pending().await
    }
}

fn denial() -> String {
    PermissionDenied::new(ToolName::new("capture").unwrap(), DenialReason::UserDenied).to_json()
}

fn request(route: Route, status: ToolStatus, content: &str, images: bool) -> ProviderRequest {
    let memory = ToolResultMemory::inline(content.len(), content.len(), false)
        .carrying(if images {
            vec![ToolImage {
                data: IMAGE.to_owned(),
                mime_type: "image/png".to_owned(),
            }]
        } else {
            vec![]
        })
        .carrying_output_fragments(vec![ToolOutputFragment::Json(
            ToolStructuredContent::parse(&json!({"marker": FRAGMENT}).to_string()).unwrap(),
        )]);
    ProviderRequest {
        model: ModelId::new(match route {
            Route::Codex => "gpt-5.4",
            Route::Grok => "grok-4",
            Route::Gateway | Route::Chat => "rust-fixture-model",
        })
        .unwrap(),
        messages: vec![
            Message::user("capture"),
            Message::assistant(
                None,
                vec![ToolCall::local(
                    ToolCallId::new("call1").unwrap(),
                    ToolName::new("capture").unwrap(),
                    "{}".to_owned(),
                )],
            ),
            Message::ToolResult {
                tool_call_id: ToolCallId::new("call1").unwrap(),
                tool_name: ToolName::new("capture").unwrap(),
                content: content.to_owned(),
                status,
                memory: Some(memory),
                created_at: None,
            },
        ],
        tools: vec![],
        selected_dynamic: vec![],
        tool_choice: Default::default(),
        options: Default::default(),
        images: VerifiedImages::none(),
    }
}

fn sent(route: Route, status: ToolStatus, content: &str, images: bool) -> Value {
    let transport = Arc::new(
        ScriptedTransport::new().answering(
            ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .body(b""),
        ),
    );
    let request = request(route, status, content, images);
    let credential = Credential::new("rust-key-01").unwrap();
    let stream = match route {
        Route::Gateway => block_on(GatewayProvider::new(transport.clone(), credential).stream(request)),
        Route::Codex => block_on(
            CodexStreamProvider::new(transport.clone(), credential, CredentialSource::HostManaged).stream(request),
        ),
        Route::Grok => block_on(
            GrokStreamProvider::new(transport.clone(), credential, CredentialSource::HostManaged).stream(request),
        ),
        Route::Chat => {
            let spec = ConfiguredProviderSpec {
                unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
                min_request_interval: None,
                session_header: None,
                id: "fixture".to_owned(),
                base_url: "https://fixture.example/v1".to_owned(),
                auth: ConfiguredAuth::None,
                protocol: trogonai_harness_gateway::ConfiguredProtocol::OpenaiChatCompletions {
                    system_messages: trogonai_harness_gateway::SystemMessages::Separate,
                    reasoning_effort: None,
                    tool_choice_mode: ToolChoiceMode::Omit,
                    fallback_models: Vec::new(),
                    list_models: false,
                },
                reviewer_model: None,
                binding_identity: [0; 32],
                model_metadata: vec![ConfiguredModelMetadata {
                    id: "rust-fixture-model".to_owned(),
                    context_window: None,
                    max_output_tokens: None,
                    supports_tool_use: Some(true),
                    supports_vision: Some(true),
                    ..Default::default()
                }],
            };
            let timing = ConfiguredStreamTiming::new(Arc::new(FixedClock::new()), Arc::new(NoDeadline));
            block_on(ConfiguredStreamProvider::new(bundle(&spec), transport.clone(), None, timing).stream(request))
        }
    };
    drop(stream.expect("a valid public provider request reaches its transport"));
    let sent = transport.sent();
    assert_eq!(sent.len(), 1, "{route:?}");
    serde_json::from_slice(sent[0].body.as_deref().expect("a request body")).unwrap()
}

fn output(route: Route, body: &Value) -> &Value {
    match route {
        Route::Gateway => &body["prompt"][2]["content"][0]["output"],
        Route::Codex | Route::Grok => &body["input"]
            .as_array()
            .unwrap()
            .iter()
            .find(|part| part["type"] == "function_call_output")
            .unwrap()["output"],
        Route::Chat => &body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|message| message["role"] == "tool")
            .unwrap()["content"],
    }
}

fn assert_denied(route: Route, status: ToolStatus, content: &str, images: bool) {
    let body = sent(route, status, content, images);
    let encoded = body.to_string();
    assert!(!encoded.contains(IMAGE), "{route:?} leaked a denied image: {body}");
    assert!(
        !encoded.contains(FRAGMENT),
        "{route:?} leaked a denied fragment: {body}"
    );
    let output = output(route, &body);
    match route {
        Route::Gateway => assert_eq!(output, &json!({"type":"execution-denied","reason":content})),
        Route::Codex | Route::Grok => assert!(
            output.as_str().expect("denial is text only").contains(content),
            "{body}"
        ),
        Route::Chat if status == ToolStatus::Error => assert_eq!(output, &format!("Tool error: {content}")),
        Route::Chat => assert_eq!(output, content),
    }
}

macro_rules! route_tests {
    ($module:ident, $route:expr) => {
        mod $module {
            use super::*;
            const ROUTE: Route = $route;

            #[test]
            fn live_denials_with_images_never_send_images_or_structured_fragments() {
                assert_denied(ROUTE, ToolStatus::Denied, &denial(), true);
            }

            #[test]
            fn restored_permission_failures_never_send_images_or_structured_fragments() {
                assert_denied(ROUTE, ToolStatus::Error, &denial(), true);
            }

            #[test]
            fn live_denial_without_images_cannot_be_replaced_by_a_structured_success() {
                assert_denied(ROUTE, ToolStatus::Denied, &denial(), false);
            }

            #[test]
            fn typed_denial_suppresses_attachments_even_without_a_structured_reason() {
                assert_denied(ROUTE, ToolStatus::Denied, "Permission denied", true);
            }

            #[test]
            fn ordinary_failures_keep_their_images_and_failure_text() {
                let body = sent(ROUTE, ToolStatus::Error, "ordinary failure", true);
                assert!(body.to_string().contains(IMAGE), "{ROUTE:?}: {body}");
                assert!(!body.to_string().contains(FRAGMENT), "{ROUTE:?}: {body}");
                let output = output(ROUTE, &body);
                match ROUTE {
                    Route::Gateway => {
                        assert_eq!(output["value"][0]["text"], "Tool error: ordinary failure")
                    }
                    Route::Codex | Route::Grok => {
                        assert_eq!(output[0]["text"], "Tool error: ordinary failure")
                    }
                    Route::Chat => assert_eq!(output, "Tool error: ordinary failure"),
                }
            }

            #[test]
            fn successful_results_keep_images_even_when_their_text_resembles_a_denial() {
                let content = denial();
                let body = sent(ROUTE, ToolStatus::Success, &content, true);
                assert!(body.to_string().contains(IMAGE), "{ROUTE:?}: {body}");
                let output = output(ROUTE, &body);
                match ROUTE {
                    Route::Gateway => assert_eq!(output["value"][0]["text"], content),
                    Route::Codex | Route::Grok => assert_eq!(output[0]["text"], content),
                    Route::Chat => assert_eq!(output, &content),
                }
            }
        }
    };
}

route_tests!(gateway, Route::Gateway);
route_tests!(codex, Route::Codex);
route_tests!(grok, Route::Grok);
route_tests!(chat, Route::Chat);

#[test]
fn successful_gateway_results_keep_their_structured_json_projection() {
    let body = sent(Route::Gateway, ToolStatus::Success, "success", false);
    assert_eq!(
        output(Route::Gateway, &body),
        &json!({"type":"json","value":{"marker":FRAGMENT}})
    );
}
