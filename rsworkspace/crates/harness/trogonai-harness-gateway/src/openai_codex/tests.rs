use super::*;

#[test]
fn host_managed_codex_request_auth_omits_bearer_and_account_headers() {
    let auth = request_auth_headers(CredentialLease::HostManaged).expect("auth");
    assert!(auth.authorization.is_none());
    assert!(auth.account_id.is_none());
}

#[test]
fn a_loopback_override_moves_the_codex_responses_endpoint() {
    let endpoint = resolve_responses_endpoint(Some("http://127.0.0.1:8787/responses")).expect("endpoint");
    assert_eq!(endpoint, "http://127.0.0.1:8787/responses");
}

#[test]
fn a_non_loopback_override_is_refused_for_codex_responses() {
    assert_eq!(
        resolve_responses_endpoint(Some("https://evil.example/responses")),
        Err(CodexEndpointError::InvalidE2EEndpoint)
    );
}

#[test]
fn codex_stream_headers_name_the_session_when_one_is_present() {
    let headers = build_stream_headers(&CodexRequestAuth::default(), Some("sess_1"));
    assert!(headers.iter().any(|(name, _)| *name == "session-id"));
    assert!(headers.iter().any(|(name, _)| *name == "x-client-request-id"));
}

#[test]
fn codex_rejects_a_model_with_control_bytes() {
    assert!(validate_model("gpt\n5").is_err());
}

#[test]
fn codex_classifies_forbidden_as_forbidden() {
    assert_eq!(classify_failure(HttpStatus::new(403)), StreamFailureKind::Forbidden);
}

struct Capture {
    content: String,
    reasoning: String,
    saw_read_file: bool,
}

impl ResponsesStreamSink for Capture {
    fn content_delta(&mut self, chunk: &str) {
        self.content.push_str(chunk);
    }

    fn reasoning_delta(&mut self, chunk: &str) {
        self.reasoning.push_str(chunk);
    }

    fn tool_started(&mut self, _id: &str, name: &str, _label: Option<&str>, _arguments_json: Option<&str>) {
        self.saw_read_file = name == "read_file";
    }
}

#[test]
fn codex_sse_maps_text_reasoning_tools_and_usage() {
    let sse_text = concat!(
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"reasoning\"}}\n\n",
        "data: {\"type\":\"response.reasoning_summary_text.delta\",\"output_index\":0,\"delta\":\"thinking\"}\n\n",
        "data: {\"type\":\"response.output_item.done\",\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[],\"encrypted_content\":\"opaque\"}}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":1,\"item\":{\"type\":\"message\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"output_index\":1,\"delta\":\"hello\"}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":2,\"item\":{\"type\":\"function_call\",\"call_id\":\"r-call\",\"name\":\"read_file\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"output_index\":2,\"delta\":\"{\\\"path\\\":\\\"README.md\\\"}\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":4}}}\n\n"
    );
    let mut source = sse_text.as_bytes();
    let cancel = CancelToken::new();
    let mut capture = Capture {
        content: String::new(),
        reasoning: String::new(),
        saw_read_file: false,
    };
    let completion = consume_sse(&mut source, &cancel, &mut capture, None, CodexLimits::default()).expect("completion");
    assert_eq!(capture.content, "hello");
    assert_eq!(capture.reasoning, "thinking");
    assert!(capture.saw_read_file);
    assert_eq!(completion.tool_calls.len(), 1);
    assert_eq!(completion.tool_calls[0].id.as_str(), "r-call");
    assert_eq!(completion.tool_calls[0].arguments_json, "{\"path\":\"README.md\"}");
    assert_eq!(completion.usage.input_tokens, Some(10));
    assert!(completion.provider_state_json.is_some());
    assert!(
        completion
            .provider_state_json
            .as_deref()
            .is_some_and(|state| state.contains("\"encrypted_content\":\"opaque\""))
    );
    assert_eq!(
        completion.finish_reason,
        Some(trogonai_harness_types::FinishReason::ToolCalls)
    );
}

fn consume_test_sse(sse_text: &str, limits: CodexLimits) -> Result<ProviderCompletion, CodexSseError> {
    let mut source = sse_text.as_bytes();
    let cancel = CancelToken::new();
    consume_sse(&mut source, &cancel, &mut IgnoreSink, None, limits)
}

struct IgnoreSink;

impl ResponsesStreamSink for IgnoreSink {}

#[test]
fn codex_rejects_cumulative_event_and_byte_limits() {
    let terminal_json = r#"{"type":"response.completed","response":{"status":"completed"}}"#;
    let terminal_event = format!("data: {terminal_json}\n\n");
    consume_test_sse(
        &terminal_event,
        CodexLimits {
            events: 1,
            aggregate_bytes: terminal_json.len(),
            ..CodexLimits::default()
        },
    )
    .expect("one event");

    let event = "data: {\"type\":\"response.reasoning_summary_part.done\"}\n\n";
    assert_eq!(
        consume_test_sse(
            &(event.to_owned() + event),
            CodexLimits {
                events: 1,
                ..CodexLimits::default()
            }
        ),
        Err(CodexSseError::ResourceLimitExceeded)
    );
    assert_eq!(
        consume_test_sse(
            &terminal_event,
            CodexLimits {
                aggregate_bytes: terminal_json.len() - 1,
                ..CodexLimits::default()
            },
        ),
        Err(CodexSseError::ResourceLimitExceeded)
    );
}

#[test]
fn codex_rejects_oversized_streamed_tool_identities() {
    assert_eq!(
        consume_test_sse(
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"call\",\"name\":\"ok\"}}\n\n",
            CodexLimits {
                tool_identity_bytes: 3,
                ..CodexLimits::default()
            },
        ),
        Err(CodexSseError::ToolCallLimitExceeded)
    );
}
