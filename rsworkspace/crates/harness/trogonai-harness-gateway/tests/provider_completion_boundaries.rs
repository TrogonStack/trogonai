#![allow(clippy::expect_used, clippy::unwrap_used)]
//! Provider transport completion requires protocol evidence, never just a closed body.

use std::sync::Arc;

use bytes::Bytes;
use futures_executor::block_on;
use futures_util::StreamExt;
use trogonai_harness_contracts::provider::{
    ProviderError, ProviderRequest, StreamEvent, StreamProvider, VerifiedImages,
};
use trogonai_harness_gateway::{
    ConfiguredAuth, ConfiguredProviderSpec, ConfiguredStreamProvider, ConfiguredStreamTiming, GatewayProvider,
    ToolChoiceMode, bundle, openai_codex, xai_grok,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::{FixedClock, ScriptedReply, ScriptedTransport};
use trogonai_harness_types::ProviderFailureCause::{self, NonRetryable, QuotaExhausted, RateLimited};
use trogonai_harness_types::{Credential, FinishReason, Message, ModelId};

struct NoDeadline;

#[async_trait::async_trait]
impl trogonai_harness_host::Timer for NoDeadline {
    async fn sleep(&self, _: std::time::Duration) {
        std::future::pending().await
    }
}

#[derive(Debug, Clone, Copy)]
enum Route {
    Gateway,
    Codex,
    Grok,
    Configured,
}
const ROUTES: [Route; 4] = [Route::Gateway, Route::Codex, Route::Grok, Route::Configured];

fn request() -> ProviderRequest {
    ProviderRequest {
        model: ModelId::new("rust/test1").unwrap(),
        messages: vec![Message::user("hello")],
        tools: vec![],
        selected_dynamic: vec![],
        tool_choice: Default::default(),
        options: Default::default(),
        images: VerifiedImages::none(),
    }
}

fn read(route: Route, wire: &str, chunk: usize) -> Vec<Result<StreamEvent, ProviderError>> {
    block_on(async {
        let transport = ScriptedTransport::new().answering(
            ScriptedReply::new(200)
                .header("content-type", "text/event-stream")
                .chunks(wire.as_bytes().chunks(chunk).map(Bytes::copy_from_slice)),
        );
        let cancel = CancelToken::new();
        let stream = match route {
            Route::Gateway => {
                GatewayProvider::new(transport, Credential::new("rust-key-01").unwrap())
                    .stream(request())
                    .await
            }
            Route::Codex => {
                openai_codex::stream_prepared(
                    &transport,
                    "{}",
                    &Default::default(),
                    None,
                    None,
                    &cancel,
                    Default::default(),
                    None,
                )
                .await
            }
            Route::Grok => {
                xai_grok::stream_prepared(
                    &transport,
                    "rust/test1",
                    "{}",
                    &Default::default(),
                    None,
                    None,
                    None,
                    &cancel,
                    None,
                )
                .await
            }
            Route::Configured => {
                let clock = FixedClock::new();
                let timing = ConfiguredStreamTiming::new(Arc::new(clock.clone()), Arc::new(NoDeadline));
                let spec = ConfiguredProviderSpec {
                    unknown_outcome: trogonai_harness_gateway::UnknownOutcome::Retry,
                    min_request_interval: None,
                    session_header: None,
                    id: "fixture".into(),
                    base_url: "https://fixture.example/v1".into(),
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
                    model_metadata: vec![],
                };
                ConfiguredStreamProvider::new(bundle(&spec), transport, None, timing)
                    .stream(request())
                    .await
            }
        };
        match stream {
            Ok(stream) => stream.collect().await,
            Err(error) => vec![Err(error)],
        }
    })
}

fn finished_success(events: &[Result<StreamEvent, ProviderError>]) -> bool {
    events.iter().any(|event| matches!(event, Ok(StreamEvent::Finished(completion)) if matches!(completion.finish_reason, Some(FinishReason::Stop | FinishReason::ToolCalls))))
}

fn wire(route: Route, complete: bool) -> String {
    match route {
        Route::Gateway => format!(
            "data: {{\"type\":\"text-delta\",\"id\":\"t1\",\"delta\":\"partial\"}}\n\n{}",
            if complete {
                "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"stop\"}}\n\n"
            } else {
                ""
            }
        ),
        Route::Codex | Route::Grok => format!(
            "data: {{\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}}\n\n{}",
            if complete {
                "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n"
            } else {
                ""
            }
        ),
        Route::Configured => format!(
            "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"content\":\"partial\"}}}}]}}\n\n{}",
            if complete {
                "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"
            } else {
                ""
            }
        ),
    }
}

#[test]
fn every_wire_family_distinguishes_an_early_close_from_a_completed_answer() {
    for route in ROUTES {
        for chunk in [1, 7, 4096] {
            let interrupted = read(route, &wire(route, false), chunk);
            assert!(!finished_success(&interrupted), "{route:?}: {interrupted:?}");
            let complete = read(route, &wire(route, true), chunk);
            assert!(finished_success(&complete), "{route:?}: {complete:?}");
            assert!(complete.iter().all(Result::is_ok), "{route:?}: {complete:?}");
        }
    }
}

#[test]
fn done_without_a_protocol_finish_does_not_turn_an_empty_close_into_success() {
    for route in ROUTES {
        for body in ["", "data: [DONE]\n\n"] {
            let events = read(route, body, 1);
            assert!(!finished_success(&events), "{route:?}: {events:?}");
        }
    }
}

#[test]
fn a_gateway_cut_tool_argument_is_tainted_instead_of_becoming_null() {
    let wire = concat!(
        "data: {\"type\":\"tool-input-start\",\"id\":\"call1\",\"toolName\":\"write_file\"}\n\n",
        "data: {\"type\":\"tool-input-delta\",\"id\":\"call1\",\"delta\":\"{\\\"path\\\":\"}\n\n",
        "data: {\"type\":\"tool-call\",\"toolCallId\":\"call1\"}\n\n",
    );
    for chunk in [1, 7, 4096] {
        let events = read(Route::Gateway, wire, chunk);
        let completion = events
            .iter()
            .find_map(|event| match event {
                Ok(StreamEvent::Finished(completion)) => Some(completion),
                _ => None,
            })
            .expect("interrupted gateway completion");
        assert_eq!(completion.finish_reason, None);
        assert_eq!(
            completion.provider_result_fault,
            Some(trogonai_harness_types::ProviderResultFault::IncompleteStreamedInput)
        );
        assert_eq!(
            completion.tool_calls[0].argument_integrity(),
            trogonai_harness_types::ArgumentIntegrity::MalformedJson
        );
        assert_ne!(completion.tool_calls[0].arguments_json, "null");
    }
}

#[test]
fn truncated_tool_arguments_never_become_a_successful_null_call_on_any_wire_family() {
    for route in ROUTES {
        let wire = match route {
            Route::Gateway => concat!(
                "data: {\"type\":\"tool-input-start\",\"id\":\"call1\",\"toolName\":\"write_file\"}\n\n",
                "data: {\"type\":\"tool-input-delta\",\"id\":\"call1\",\"delta\":\"{\\\"path\\\":\"}\n\n",
                "data: {\"type\":\"tool-call\",\"toolCallId\":\"call1\"}\n\n",
            ),
            Route::Codex | Route::Grok => concat!(
                "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc1\",\"call_id\":\"call1\",\"name\":\"write_file\",\"arguments\":\"\"}}\n\n",
                "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":0,\"item_id\":\"fc1\",\"delta\":\"{\\\"path\\\":\"}\n\n",
            ),
            Route::Configured => {
                "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call1\",\"type\":\"function\",\"function\":{\"name\":\"write_file\",\"arguments\":\"{\\\"path\\\":\"}}]}}]}\n\n"
            }
        };
        for chunk in [1, 7, 4096] {
            let events = read(route, wire, chunk);
            assert!(!finished_success(&events), "{route:?}: {events:?}");
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event, Ok(StreamEvent::ToolCallStarted { .. }))),
                "{route:?}: {events:?}"
            );
            for event in &events {
                if let Ok(StreamEvent::Finished(completion)) = event {
                    for call in &completion.tool_calls {
                        assert_ne!(call.arguments_json, "null", "{route:?}");
                        assert_eq!(
                            call.argument_integrity(),
                            trogonai_harness_types::ArgumentIntegrity::MalformedJson
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn gateway_structured_failure_precedence_is_bounded_and_preserves_finish_authority() {
    let cases = [
        (
            r#"{"error":{"code":"insufficient_quota"},"statusCode":429}"#,
            Some(QuotaExhausted),
        ),
        (r#"{"statusCode":400}"#, Some(NonRetryable)),
        (
            r#"{"error":{"type":"AI_APICallError","statusCode":401}}"#,
            Some(NonRetryable),
        ),
        (r#"{"error":{"param":{"statusCode":403}}}"#, Some(NonRetryable)),
        (
            r#"{"error":{"type":"error","error":{"type":"invalid_request_error"}}}"#,
            Some(NonRetryable),
        ),
        (
            r#"{"error":{"type":"rate_limit_error","details":{"error_code":"enforced_spend_limit_reached"}}}"#,
            Some(QuotaExhausted),
        ),
        (r#"{"error":{"type":"rate_limit_error"}}"#, Some(RateLimited)),
        (r#"{"error":{"code":"rate_limit_exceeded"}}"#, Some(RateLimited)),
        (r#"{"statusCode":429}"#, Some(RateLimited)),
        (r#"{"error":{"type":"AI_APICallError"}}"#, None),
        (r#"{"error":"insufficient_quota"}"#, None),
        (r#"{"error":{"message":"invalid_request_error"}}"#, None),
        (r#"{"error":{"code":"future_error"},"statusCode":"400"}"#, None),
    ];
    for (fields, expected) in cases {
        for finish in [Some("error"), Some("stop"), Some("content-filter"), None] {
            let mut error: serde_json::Value = serde_json::from_str(fields).unwrap();
            error["type"] = "error".into();
            let mut wire = format!("data: {error}\n\n");
            if let Some(reason) = finish {
                wire.push_str(&format!(
                    "data: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"{reason}\"}}}}\n\n"
                ));
            }
            let events = read(Route::Gateway, &wire, 7);
            let completion = events
                .iter()
                .find_map(|event| match event {
                    Ok(StreamEvent::Finished(completion)) => Some(completion),
                    _ => None,
                })
                .expect("completed stream");
            let cause = if matches!(finish, Some("stop" | "content-filter")) {
                None
            } else {
                expected
            };
            assert_eq!(completion.provider_failure_cause, cause, "{wire}");
            if finish.is_none() {
                assert_eq!(
                    completion.finish_reason,
                    matches!(expected, Some(NonRetryable | QuotaExhausted)).then_some(FinishReason::ProviderError)
                );
            }
        }
    }
}

#[test]
fn terminal_sse_diagnostic_follows_the_deciding_event() {
    let transient = r#"data: {"type":"error","code":"gateway_stream_timeout","message":"temporary"}

"#;
    let terminal = r#"data: {"type":"error","error":{"type":"AI_APICallError","error":{"code":"invalid_request_error","message":"invalid schema"}}}

"#;
    let finish = "data: {\"type\":\"finish\",\"finishReason\":{\"unified\":\"error\"}}\n\n";
    for wire in [
        format!("{transient}{terminal}{finish}"),
        format!("{terminal}{transient}{finish}"),
    ] {
        let events = read(Route::Gateway, &wire, 11);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Ok(StreamEvent::Finished(completion))
            if completion.provider_failure_detail.as_deref() == Some("invalid_request_error: invalid schema")
            && completion.provider_failure_cause == Some(trogonai_harness_types::ProviderFailureCause::NonRetryable))),
            "{events:?}"
        );
    }
}

#[test]
fn a_finish_only_timeout_keeps_its_cause_on_an_ordinary_stop() {
    for reason in ["stop", "content-filter"] {
        let wire = format!(
            "data: {{\"type\":\"finish\",\"finishReason\":{{\"unified\":\"{reason}\",\"raw\":\"gateway_stream_timeout\"}}}}\n\n"
        );
        let events = read(Route::Gateway, &wire, 7);
        let completion = events
            .iter()
            .find_map(|event| match event {
                Ok(StreamEvent::Finished(completion)) => Some(completion),
                _ => None,
            })
            .expect("completed stream");
        assert_eq!(
            completion.provider_failure_cause,
            (reason == "stop").then_some(ProviderFailureCause::GatewayStreamTimeout)
        );
    }
}

#[test]
fn configured_length_completion_reaches_the_agent_with_its_partial_call() {
    let wire = concat!(
        "data: {\"choices\":[{\"index\":0,\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"cut-call\",\"type\":\"function\",\"function\":{\"name\":\"shell\",\"arguments\":\"{\"}}]},\"finish_reason\":null}]}\n\n",
        "data: {\"choices\":[{\"index\":0,\"delta\":{},\"finish_reason\":\"length\"}]}\n\n",
        "data: [DONE]\n\n"
    );
    let events = read(Route::Configured, wire, 7);
    let completion = events
        .iter()
        .find_map(|event| match event {
            Ok(StreamEvent::Finished(completion)) => Some(completion),
            _ => None,
        })
        .expect("length remains a completion rather than a retryable transport failure");
    assert_eq!(completion.finish_reason, Some(FinishReason::Length));
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].arguments_json, "{");
}

#[test]
fn a_chat_completions_quota_refusal_inside_an_open_stream_ends_as_the_http_refusal_does() {
    for error in [
        r#"{"code":"insufficient_quota","message":"You exceeded your current quota."}"#,
        r#"{"code":"organization_spend_limit_exceeded"}"#,
        r#"{"type":"rate_limit_error","details":{"error_code":"enforced_spend_limit_reached"}}"#,
        // A router that echoes the HTTP status as `code` leaves the quota in `type`.
        r#"{"type":"insufficient_quota","code":"429","message":"You exceeded your current quota."}"#,
    ] {
        let wire = format!("data: {{\"error\":{error}}}\n\ndata: [DONE]\n\n");
        let events = read(Route::Configured, &wire, 7);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, Err(ProviderError::QuotaExhausted))),
            "{error}: {events:?}"
        );
    }
    let wire = "data: {\"error\":{\"code\":\"rate_limit_exceeded\"}}\n\ndata: [DONE]\n\n";
    let events = read(Route::Configured, wire, 7);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, Err(ProviderError::QuotaExhausted))),
        "{events:?}"
    );
}
