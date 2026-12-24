use crate::sse::FixedSource;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use trogonai_harness_contracts::provider::{RequestData, RequestOptions, ToolSelection};
use trogonai_harness_types::ModelId;
use trogonai_harness_types::chat::Message;

use super::*;
use trogonai_harness_contracts::schema::{Fields, JsonType, ObjectSchema, Property, PropertyValue};
use trogonai_harness_contracts::tool::{PermissionTarget, ToolRisk, ToolSpec};
use trogonai_harness_types::ToolName;

fn test_request() -> RequestData {
    RequestData {
        model: ModelId::new("opaque/local-model:8b").expect("model"),
        instructions: vec![Message::system("first"), Message::system("second")],
        messages: vec![Message::user("hi")],
        tools: ToolSelection::default(),
        tool_choice: ToolChoice::Auto,
        options: RequestOptions::default(),
        images: trogonai_harness_contracts::provider::VerifiedImages::none(),
    }
}

fn test_tool_request() -> RequestData {
    let read = ToolSpec {
        name: ToolName::new("read_file").expect("name"),
        description: "Read a file.".to_owned(),
        input_schema: ObjectSchema::Fields(Fields {
            properties: vec![Property::new("path", PropertyValue::of(JsonType::String))],
            required: vec!["path".to_owned()],
            additional_properties: Some(false),
            ..Fields::default()
        })
        .to_json(),
        risk: ToolRisk::ReadOnly,
        permission_target: PermissionTarget::ToolName,
        permission_category: None,
    };
    let shell = ToolSpec {
        name: ToolName::new("shell").expect("name"),
        description: "Run a command.".to_owned(),
        input_schema: ObjectSchema::Fields(Fields {
            properties: vec![Property::new(
                "request",
                PropertyValue::Object(ObjectSchema::Fields(Fields {
                    properties: vec![Property::new("command", PropertyValue::of(JsonType::String))],
                    required: vec!["command".to_owned()],
                    ..Fields::default()
                })),
            )],
            ..Fields::default()
        })
        .to_json(),
        risk: ToolRisk::ReadOnly,
        permission_target: PermissionTarget::ToolName,
        permission_category: None,
    };
    RequestData {
        tools: ToolSelection {
            advertised: vec![read, shell],
            ..ToolSelection::default()
        },
        ..test_request()
    }
}

fn accept(reducer: &mut Reducer, data: &str) -> Result<(), ReducerError> {
    reducer.accept(data, false)?;
    Ok(())
}

fn finish(reducer: &mut Reducer, terminal: &str) -> Result<ProviderCompletion, ReducerError> {
    accept(reducer, terminal)?;
    accept(reducer, "[DONE]")?;
    reducer.finish(false)
}

const TEST_STOP: &str = r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#;
const TEST_TOOLS_FINISH: &str = r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#;
const TEST_TEXT: &str = r#"{"id":"chat-1","model":"resolved-model","choices":[{"index":0,"delta":{"role":"assistant","content":"hello"},"finish_reason":null}]}"#;
const TEST_CALL: &str = r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"q-call","type":"function","function":{"name":"read_file","arguments":"{\"path\":\"x\"}"}}]}}]}"#;

#[test]
fn a_reported_charge_becomes_the_turns_charged_amount() {
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_TEXT).expect("text");
    let completion = finish(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":1200,"completion_tokens":300,"cost":0.00412,"opencode":{"billing_source":"balance"}}}"#,
    )
    .expect("completion");
    assert_eq!(completion.usage.charged_micros, Some(4_120));
    assert_eq!(completion.usage.input_tokens, Some(1200));
}

#[test]
fn a_turn_covered_by_a_plan_is_charged_nothing() {
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_TEXT).expect("text");
    let completion = finish(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":1,"cost":0,"opencode":{"billing_source":"go"}}}"#,
    )
    .expect("completion");
    assert_eq!(completion.usage.charged_micros, Some(0));
}

#[test]
fn a_stream_without_a_usable_charge_reports_none() {
    for usage in [
        r#"{"prompt_tokens":5,"completion_tokens":1}"#,
        r#"{"prompt_tokens":5,"completion_tokens":1,"cost":"0.01"}"#,
        r#"{"prompt_tokens":5,"completion_tokens":1,"cost":-1}"#,
    ] {
        let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
        accept(&mut reducer, TEST_TEXT).expect("text");
        let terminal = format!(r#"{{"choices":[{{"index":0,"delta":{{}},"finish_reason":"stop"}}],"usage":{usage}}}"#);
        let completion = finish(&mut reducer, &terminal).expect("completion");
        assert_eq!(completion.usage.charged_micros, None, "{usage}");
    }
}

#[test]
fn reasoning_fields_survive_completed_response() {
    for field in ["reasoning", "reasoning_content"] {
        let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
        for fragment in ["think ", "carefully"] {
            let chunk = format!(r#"{{"choices":[{{"index":0,"delta":{{"{field}":"{fragment}"}}}}]}}"#);
            accept(&mut reducer, &chunk).expect("accept");
        }
        accept(&mut reducer, TEST_TEXT).expect("text");
        let result = finish(&mut reducer, TEST_STOP).expect("finish");
        assert_eq!(result.content.as_deref(), Some("hello"));
        let state = result.provider_state_json.expect("state");
        let parsed: Value = serde_json::from_str(&state).expect("json");
        assert_eq!(parsed.get(field).and_then(Value::as_str), Some("think carefully"));
    }
}

#[test]
fn nullable_cache_and_reasoning_usage_survive_every_stream_split() {
    for chunk in [1, 7, 4096] {
        for (details, expected) in [
            (serde_json::json!({}), None),
            (serde_json::json!({"cached_tokens":0}), Some(0)),
            (serde_json::json!({"cached_tokens":4}), Some(4)),
        ] {
            let terminal = serde_json::json!({"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":9,"completion_tokens":0,"prompt_tokens_details":details,"completion_tokens_details":{"reasoning_tokens":0}}});
            let wire = format!("data: {terminal}\n\ndata: [DONE]\n\n");
            let mut source = FixedSource::chunked(wire.as_bytes(), chunk);
            let mut observer = Observer {
                cancel_on_reasoning: false,
                flag: Arc::new(AtomicBool::new(false)),
                reasoning_count: 0,
                content_count: 0,
            };
            let completion = consume_stream(
                &mut source,
                &test_request(),
                Limits::default(),
                &mut observer,
                &CancelToken::new(),
            )
            .unwrap();
            assert_eq!(completion.usage.cache_read_tokens, expected);
            assert_eq!(completion.usage.cache_write_tokens, None);
            assert_eq!(completion.usage.reasoning_tokens, Some(0));
        }
    }
}

#[test]
fn cumulative_usage_reaches_final_counts() {
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    accept(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{"content":"hello"}}],"usage":{"prompt_tokens":10,"completion_tokens":1,"total_tokens":11}}"#,
    )
    .expect("first");
    accept(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{"content":" world"}}],"usage":{"prompt_tokens":10,"completion_tokens":2,"total_tokens":12}}"#,
    )
    .expect("second");
    accept(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13}}"#,
    )
    .expect("terminal");
    accept(
        &mut reducer,
        r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13}}"#,
    )
    .expect("trailer");
    accept(&mut reducer, "[DONE]").expect("done");
    let result = reducer.finish(false).expect("finish");
    assert_eq!(result.usage.input_tokens, Some(10));
    assert_eq!(result.usage.output_tokens, Some(3));
    assert_eq!(result.content.as_deref(), Some("hello world"));
}

#[test]
fn a_repeated_tool_calls_finish_carrying_usage_is_accepted() {
    // OpenRouter sends the finish chunk, then repeats it with the usage.
    let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_CALL).expect("call");
    accept(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{"content":"","role":"assistant","reasoning":null},"finish_reason":"tool_calls"}]}"#,
    )
    .expect("finish");
    let result = finish(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{"content":"","role":"assistant"},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13}}"#,
    )
    .expect("repeated finish");
    assert_eq!(result.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(result.tool_calls[0].name.as_str(), "read_file");
    assert_eq!(result.usage.output_tokens, Some(3));
}

#[test]
fn a_repeated_finish_with_a_different_reason_is_refused() {
    let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_CALL).expect("call");
    accept(&mut reducer, TEST_TOOLS_FINISH).expect("finish");
    let error = accept(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13}}"#,
    )
    .expect_err("conflicting finish");
    assert!(matches!(error, ReducerError::InconsistentFinishReason));
}

#[test]
fn tool_calls_finish_with_required_tools() {
    let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_CALL).expect("call");
    let result = finish(&mut reducer, TEST_TOOLS_FINISH).expect("finish");
    assert_eq!(result.tool_calls[0].name.as_str(), "read_file");
    assert_eq!(result.finish_reason, Some(FinishReason::ToolCalls));
}

fn call_wire(name: &str, arguments: &str) -> String {
    serde_json::json!({"choices":[{"index":0,"delta":{"tool_calls":[
        {"index":0,"id":"q-call","type":"function","function":{"name":name,"arguments":arguments}}
    ]}}]})
    .to_string()
}

#[test]
fn unadvertised_names_and_invalid_arguments_are_returned_as_sent() {
    let cases = [
        ("not_advertised", r#"{"path":"a"}"#),
        ("read_file", ""),
        ("read_file", "{"),
        ("read_file", "[]"),
        ("read_file", "null"),
        ("read_file", "3"),
        ("read_file", "{}junk"),
        ("read_file", r#"{"x":1,"x":2}"#),
    ];
    for (name, arguments) in cases {
        let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
        accept(&mut reducer, &call_wire(name, arguments)).expect("call");
        let result = finish(&mut reducer, TEST_TOOLS_FINISH).expect("finish");
        assert_eq!(result.tool_calls[0].name.as_str(), name);
        assert_eq!(result.tool_calls[0].arguments_json, arguments);
    }
}

#[test]
fn wire_checks_still_reject_bad_names_and_ids() {
    let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, &call_wire("read file", "{}")).expect("call");
    assert_eq!(
        finish(&mut reducer, TEST_TOOLS_FINISH).unwrap_err(),
        ReducerError::InvalidToolName
    );
    let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
    let nameless =
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"x","function":{"arguments":"{}"}}]}}]}"#;
    accept(&mut reducer, nameless).expect("call");
    assert_eq!(
        finish(&mut reducer, TEST_TOOLS_FINISH).unwrap_err(),
        ReducerError::InvalidToolName
    );
}

#[test]
fn cancellation_is_observed() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    assert_eq!(reducer.accept("{}", true), Err(ReducerError::Cancelled));
}

#[test]
fn finish_reason_length_remains_a_completion() {
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    accept(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{},"finish_reason":"length"}]}"#,
    )
    .expect("terminal");
    accept(&mut reducer, "[DONE]").expect("done");
    assert_eq!(reducer.finish(false).unwrap().finish_reason, Some(FinishReason::Length));
}

fn in_stream_failure(data: &str) -> (StreamFailureKind, String) {
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_TEXT).expect("text");
    match reducer.accept(data, false) {
        Err(ReducerError::Provider { kind, detail }) => (kind, detail),
        other => panic!("expected an in-stream provider failure, got {other:?}"),
    }
}

#[test]
fn an_error_chunk_with_code_429_is_a_rate_limit() {
    for code in [
        "429",
        r#""429""#,
        r#""rate_limit_exceeded""#,
        r#""rate_limited""#,
        r#""rate_limit_error""#,
    ] {
        let (kind, detail) = in_stream_failure(&format!(
            r#"{{"error":{{"code":{code},"message":"upstream is throttled"}},"choices":[{{"index":0,"delta":{{}},"finish_reason":"error"}}]}}"#
        ));
        assert_eq!(kind, StreamFailureKind::RateLimited, "code {code}");
        assert_eq!(detail, "upstream is throttled");
    }
}

#[test]
fn an_error_chunk_with_a_server_status_is_retryable_upstream_trouble() {
    let (kind, _) = in_stream_failure(r#"{"error":{"code":502,"message":"bad gateway"}}"#);
    assert_eq!(kind, StreamFailureKind::BadGateway);
}

#[test]
fn an_error_chunk_naming_an_upstream_error_is_a_retryable_bad_gateway() {
    let (kind, _) =
        in_stream_failure(r#"{"error":{"code":"upstream_error","message":"The model is temporarily unavailable."}}"#);
    assert_eq!(kind, StreamFailureKind::BadGateway);
}

#[test]
fn an_error_chunk_naming_a_busy_provider_is_retryable_unavailability() {
    for code in [
        "capacity_exceeded",
        "model_backend_error",
        "model_backend_unavailable",
        "overloaded",
        "overloaded_error",
        "service_unavailable",
    ] {
        let (kind, _) = in_stream_failure(&format!(
            r#"{{"error":{{"code":"{code}","message":"Model capacity is unavailable."}}}}"#
        ));
        assert_eq!(kind, StreamFailureKind::Unavailable, "code {code}");
    }
}

#[test]
fn an_error_chunk_the_runtime_cannot_classify_still_ends_the_stream_unretried() {
    for data in [
        r#"{"error":{"message":"something went wrong"}}"#,
        r#"{"error":{"code":"weird","message":"x"}}"#,
        r#"{"error":{"code":418,"message":"x"}}"#,
        r#"{"error":{"code":200,"message":"x"}}"#,
    ] {
        let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
        accept(&mut reducer, TEST_TEXT).expect("text");
        assert!(
            matches!(reducer.accept(data, false), Err(ReducerError::ProviderError { .. })),
            "{data}"
        );
    }
}

#[test]
fn an_unclassified_error_chunk_keeps_the_providers_bounded_message() {
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_TEXT).expect("text");
    assert_eq!(
        reducer.accept(r#"{"error":{"message":"something went wrong"}}"#, false),
        Err(ReducerError::ProviderError {
            detail: "something went wrong".to_owned()
        })
    );

    let message = "\u{e9}".repeat(MAX_ERROR_DETAIL_BYTES);
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_TEXT).expect("text");
    let Err(ReducerError::ProviderError { detail }) =
        reducer.accept(&format!(r#"{{"error":{{"message":"{message}"}}}}"#), false)
    else {
        panic!("expected an unclassified provider error");
    };
    assert!(detail.len() <= MAX_ERROR_DETAIL_BYTES);
    assert!(message.starts_with(&detail));
    assert!(!detail.is_empty());
}

#[test]
fn an_error_chunk_without_a_message_still_says_something() {
    let (kind, detail) = in_stream_failure(r#"{"error":{"code":503}}"#);
    assert_eq!(kind, StreamFailureKind::Unavailable);
    assert_eq!(detail, "the provider reported an error");
}

#[test]
fn an_error_chunk_keeps_a_bounded_detail() {
    let message = "\u{e9}".repeat(MAX_ERROR_DETAIL_BYTES);
    let (_, detail) = in_stream_failure(&format!(r#"{{"error":{{"code":500,"message":"{message}"}}}}"#));
    assert!(detail.len() <= MAX_ERROR_DETAIL_BYTES);
    assert!(!detail.is_empty());
}

#[test]
fn malformed_chunk_poison_finish() {
    let mut reducer = Reducer::new(&test_request(), Limits::default()).expect("reducer");
    assert_eq!(
        reducer.accept(r#"{"choices":[{"index":0,"delta":{"reasoning":{}}}]}"#, false),
        Err(ReducerError::InvalidChunk)
    );
    assert_eq!(reducer.finish(false), Err(ReducerError::StreamClosed));
}

struct Observer {
    cancel_on_reasoning: bool,
    flag: Arc<AtomicBool>,
    reasoning_count: usize,
    content_count: usize,
}

impl ChatCompletionsStreamSink for Observer {
    fn reasoning_delta(&mut self, chunk: &str) {
        assert_eq!(chunk, "think\n");
        self.reasoning_count += 1;
        if self.cancel_on_reasoning {
            self.flag.store(true, Ordering::SeqCst);
        }
    }

    fn content_delta(&mut self, _chunk: &str) {
        self.content_count += 1;
    }
}

#[test]
fn consume_stream_checks_cancellation_before_content() {
    let wire = format!(
        "data: {{\"choices\":[{{\"index\":0,\"delta\":{{\"reasoning\":\"think\\n\",\"content\":\"answer\"}}}}]}}\n\ndata: {TEST_STOP}\n\ndata: [DONE]\n\n"
    );
    for cancel_on_reasoning in [false, true] {
        let flag = Arc::new(AtomicBool::new(false));
        let mut observer = Observer {
            cancel_on_reasoning,
            flag: Arc::clone(&flag),
            reasoning_count: 0,
            content_count: 0,
        };
        let cancel = CancelToken::from_flag(Arc::clone(&flag));
        let mut source = FixedSource::chunked(wire.as_bytes(), wire.len());
        let result = consume_stream(&mut source, &test_request(), Limits::default(), &mut observer, &cancel);
        if cancel_on_reasoning {
            assert!(matches!(
                result,
                Err(ConsumeStreamError::Reducer(ReducerError::Cancelled))
            ));
        } else {
            result.expect("stream");
        }
        assert_eq!(observer.reasoning_count, 1);
        assert_eq!(observer.content_count, usize::from(!cancel_on_reasoning));
    }
}

#[test]
fn text_streamed_after_a_tool_calls_finish_stays_with_the_turn() {
    // NVIDIA-served models stream the words that led up to a call after the finish.
    let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_CALL).expect("call");
    accept(&mut reducer, TEST_TOOLS_FINISH).expect("finish");
    let late = reducer
        .accept(
            r#"{"choices":[{"index":0,"delta":{"content":"The sum is 6."}}]}"#,
            false,
        )
        .expect("late text");
    assert_eq!(late.content.as_deref(), Some("The sum is 6."));
    let result = finish(
        &mut reducer,
        r#"{"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":3,"total_tokens":13}}"#,
    )
    .expect("usage");
    assert_eq!(result.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(result.tool_calls[0].name.as_str(), "read_file");
    assert_eq!(result.content.as_deref(), Some("The sum is 6."));
}

#[test]
fn a_tool_call_streamed_after_the_finish_is_refused() {
    let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_CALL).expect("call");
    accept(&mut reducer, TEST_TOOLS_FINISH).expect("finish");
    let error = accept(
        &mut reducer,
        r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"c2","type":"function","function":{"name":"read_file","arguments":"{}"}}]}}]}"#,
    )
    .expect_err("late call");
    assert!(matches!(error, ReducerError::InconsistentFinishReason));
}

#[test]
fn a_tool_call_finished_with_stop_settles_as_a_tool_turn() {
    // NVIDIA-served models finish a turn that called tools with `stop`.
    let mut reducer = Reducer::new(&test_tool_request(), Limits::default()).expect("reducer");
    accept(&mut reducer, TEST_CALL).expect("call");
    let result = finish(&mut reducer, TEST_STOP).expect("finish");
    assert_eq!(result.finish_reason, Some(FinishReason::ToolCalls));
    assert_eq!(result.tool_calls[0].name.as_str(), "read_file");
}
