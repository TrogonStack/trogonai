use super::*;

const URL_REQUIRED: &str = "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32042,\"message\":\"URL elicitation required\",\"data\":{\"elicitations\":[{\"mode\":\"url\",\"message\":\"Authorize\",\"url\":\"https://example.test/connect\",\"elicitationId\":\"legacy-url\"}]}}}";

fn server(name: &str) -> McpServerId {
    McpServerId::new(name).expect("a server name")
}

fn tool(name: &str) -> ToolName {
    ToolName::new(name).expect("a tool name")
}

fn extract_legacy(response: &str) -> CallResult {
    extract(&ExtractOptions {
        server_name: &server("server"),
        tool_name: &tool("mcp__server__tool"),
        response,
        limit: OutputLimit::DEFAULT,
        protocol: tools_feature::Protocol::Legacy,
        output_schema_json: None,
        legacy_wire: None,
    })
}

fn parsed(result: &CallResult) -> Value {
    serde_json::from_str(&result.model_output).expect("the envelope is JSON")
}

#[test]
fn every_content_item_the_server_sent_reaches_the_model() {
    const PNG: &str =
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";
    let result = extract_legacy(&format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"hello \"}},{{\"type\":\"image\",\"data\":\"{PNG}\",\"mimeType\":\"image/png\"}},{{\"type\":\"text\",\"text\":\"world\"}}]}}}}"
    ));
    assert_eq!(result.status, CallStatus::Success);
    assert_eq!(result.images.len(), 1);
    assert_eq!(result.images[0].data, PNG);
    assert_eq!(result.images[0].mime_type, "image/png");

    let envelope = parsed(&result);
    assert_eq!(envelope["server"], Value::from("server"));
    let content = envelope["result"]["content"].as_array().expect("a content array");
    assert_eq!(content[0]["text"], Value::from("hello "));
    assert!(content[1].get("data").is_none());
    assert_eq!(content[1]["delivery"], Value::from("image content"));
    assert_eq!(content[2]["text"], Value::from("world"));
}

#[test]
fn an_image_larger_than_the_output_cap_still_reaches_the_model() {
    let mut png_bytes = b"\x89PNG\r\n\x1a\n".to_vec();
    png_bytes.extend(std::iter::repeat_n(0u8, 100_000));
    let png = trogonai_harness_text::base64::encode(&png_bytes);
    let result = extract(&ExtractOptions {
        server_name: &server("server"),
        tool_name: &tool("mcp__server__tool"),
        response: &format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"content\":[{{\"type\":\"image\",\"data\":\"{png}\",\"mimeType\":\"image/png\"}}]}}}}"
        ),
        limit: OutputLimit { max_bytes: 128 },
        protocol: tools_feature::Protocol::Legacy,
        output_schema_json: None,
        legacy_wire: None,
    });
    assert_eq!(result.status, CallStatus::Success);
    assert_eq!(result.images.len(), 1);
    assert_eq!(result.images[0].mime_type, "image/png");
}

#[test]
fn a_protocol_error_keeps_the_sentence_the_server_wrote() {
    let result =
        extract_legacy("{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-1,\"message\":\"something failed\"}}");
    assert_eq!(result.status, CallStatus::ProtocolFailure);
    assert!(result.model_output.contains("something failed"));
}

#[test]
fn a_modern_response_keeps_typed_error_data_and_accepts_an_empty_result() {
    let rendered = extract(&ExtractOptions {
        server_name: &server("server"),
        tool_name: &tool("mcp__server__tool"),
        response: "{\"jsonrpc\":\"2.0\",\"id\":1,\"error\":{\"code\":-32602,\"message\":\"Invalid tool arguments\",\"data\":{\"field\":\"path\"}}}",
        limit: OutputLimit::DEFAULT,
        protocol: tools_feature::Protocol::Modern,
        output_schema_json: None,
        legacy_wire: None,
    });
    assert_eq!(rendered.status, CallStatus::ProtocolFailure);
    assert!(rendered.model_output.contains("Invalid tool arguments"));
    assert!(rendered.model_output.contains("\"field\""));

    let missing = extract(&ExtractOptions {
        server_name: &server("server"),
        tool_name: &tool("mcp__server__tool"),
        response: "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[]}}",
        limit: OutputLimit::DEFAULT,
        protocol: tools_feature::Protocol::Modern,
        output_schema_json: None,
        legacy_wire: None,
    });
    assert_eq!(missing.status, CallStatus::Success);
}

#[test]
fn a_tool_that_reports_its_own_failure_is_not_a_protocol_failure() {
    let result = extract_legacy(
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"no such file\"}],\"isError\":true}}",
    );
    assert_eq!(result.status, CallStatus::ToolFailure);
    assert!(result.model_output.contains("no such file"));
}

#[test]
fn a_question_comes_back_as_something_to_answer_rather_than_something_to_read() {
    let result = extract(&ExtractOptions {
        server_name: &server("server"),
        tool_name: &tool("mcp_server_confirm"),
        response: "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"resultType\":\"input_required\",\"inputRequests\":{\"confirm\":{\"method\":\"elicitation/create\",\"params\":{\"message\":\"Continue?\",\"requestedSchema\":{\"type\":\"object\",\"properties\":{\"confirmed\":{\"type\":\"boolean\"}}}}}},\"requestState\":{\"opaque\":true}}}",
        limit: OutputLimit { max_bytes: 64 * 1024 },
        protocol: tools_feature::Protocol::Modern,
        output_schema_json: None,
        legacy_wire: None,
    });
    assert_eq!(result.status, CallStatus::InputRequired);
    let required = result.input_required.as_ref().expect("a question");
    assert!(required.input_requests_json.contains("\"confirm\""));
    assert_eq!(required.request_state_json.as_deref(), Some("{\"opaque\":true}"));
    assert!(!required.legacy_retry_without_responses);
    assert!(result.model_output.contains("\"resultType\":\"input_required\""));
    assert!(result.model_output.contains("\"requestState\":{\"opaque\":true}"));
}

#[test]
fn a_url_required_error_becomes_a_retry_only_on_the_wire_that_defines_it() {
    let result = extract(&ExtractOptions {
        server_name: &server("server"),
        tool_name: &tool("mcp_server_authorize"),
        response: URL_REQUIRED,
        limit: OutputLimit { max_bytes: 64 * 1024 },
        protocol: tools_feature::Protocol::Legacy,
        output_schema_json: None,
        legacy_wire: Some(elicitation::Wire::LegacyMcp202511),
    });
    assert_eq!(result.status, CallStatus::InputRequired);
    let required = result.input_required.as_ref().expect("a question");
    assert!(required.legacy_retry_without_responses);
    assert!(required.request_state_json.is_none());
    assert!(required.input_requests_json.contains("\"legacy-url\""));

    let older = extract(&ExtractOptions {
        server_name: &server("server"),
        tool_name: &tool("tool"),
        response: URL_REQUIRED,
        limit: OutputLimit { max_bytes: 64 * 1024 },
        protocol: tools_feature::Protocol::Legacy,
        output_schema_json: None,
        legacy_wire: Some(elicitation::Wire::LegacyMcp202506),
    });
    assert_eq!(older.status, CallStatus::ProtocolFailure);
    assert!(older.input_required.is_none());
}

#[test]
fn a_response_this_client_cannot_read_is_a_bounded_protocol_failure() {
    for response in [
        "{not json",
        "{\"jsonrpc\":\"2.0\",\"id\":1}",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":[]}",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{}}",
        "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"content\":{}}}",
    ] {
        let result = extract_legacy(response);
        assert_eq!(result.status, CallStatus::ProtocolFailure, "response: {response}");
        assert!(result.model_output.starts_with("MCP protocol failure: "));
    }
}

#[test]
fn a_result_over_the_cap_stays_valid_json_bounded_and_verbatim() {
    let needle = "MY_NOTE_TOKEN=abcdefgh";
    let large_text = format!("{needle}{}", "x".repeat(1800));
    let response = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{large_text}\"}}]}}}}"
    );
    let result = extract(&ExtractOptions {
        server_name: &server("filesystem"),
        tool_name: &tool("mcp__filesystem__dump"),
        response: &response,
        limit: OutputLimit { max_bytes: 1024 },
        protocol: tools_feature::Protocol::Legacy,
        output_schema_json: None,
        legacy_wire: None,
    });

    assert!(result.model_output.len() <= 1024);
    assert!(result.model_output.contains(needle));
    assert!(!result.model_output.contains("[redacted]"));
    assert!(
        result
            .model_output
            .contains("mcp tool result truncated for filesystem/mcp__filesystem__dump")
    );

    let envelope = parsed(&result);
    assert_eq!(envelope["server"], Value::from("filesystem"));
    assert_eq!(envelope["result"]["truncated"], Value::from(true));
}

#[test]
fn a_result_with_no_text_in_it_is_still_a_complete_envelope() {
    let numbers = (0..400).map(|value| value.to_string()).collect::<Vec<_>>().join(",");
    let response = format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"content\":[],\"structuredContent\":{{\"rows\":[{numbers}]}}}}}}"
    );
    let result = extract(&ExtractOptions {
        server_name: &server("server"),
        tool_name: &tool("mcp__server__rows"),
        response: &response,
        limit: OutputLimit { max_bytes: 512 },
        protocol: tools_feature::Protocol::Legacy,
        output_schema_json: None,
        legacy_wire: None,
    });

    assert!(result.model_output.len() <= 512);
    let envelope = parsed(&result);
    assert_eq!(envelope["result"]["truncated"], Value::from(true));
    assert!(
        envelope["result"]["content"][0]["text"]
            .as_str()
            .expect("the notice")
            .contains("mcp tool result truncated")
    );
}

#[test]
fn a_frame_too_large_to_parse_still_names_what_refused_it() {
    let rendered = frame_too_large_result(&server("files"), &tool("mcp__files__read"), 4096);
    let envelope: Value = serde_json::from_str(&rendered).expect("the envelope is JSON");
    assert_eq!(envelope["server"], Value::from("files"));
    assert_eq!(envelope["tool"], Value::from("mcp__files__read"));
    assert_eq!(envelope["error"]["kind"], Value::from("response_frame_too_large"));
    assert_eq!(envelope["error"]["cap_bytes"], Value::from(4096));
}

#[test]
fn a_refused_frame_is_a_protocol_failure_that_asks_for_nothing() {
    let result = frame_too_large_call_result(&server("files"), &tool("mcp__files__read"), 4096, &Tracer::disabled());
    assert_eq!(result.status, CallStatus::ProtocolFailure);
    assert!(result.input_required.is_none());
    let envelope: Value = serde_json::from_str(&result.model_output).expect("the envelope is JSON");
    assert_eq!(envelope["error"]["cap_bytes"], Value::from(4096));
}

#[test]
fn a_diagnostic_carries_sanitized_message_and_data_verbatim() {
    let rendered = protocol_diagnostic(
        -32000,
        "failed for TOKEN=secret-value",
        Some("{\"api_key\":\"secret-value\"}"),
    );
    assert!(rendered.starts_with("MCP protocol error -32000: "));
    assert!(rendered.contains("TOKEN=secret-value"));
    assert!(rendered.contains("; data="));
    assert!(rendered.contains("\"api_key\":\"secret-value\""));

    let plain = protocol_diagnostic(-1, "nothing attached", None);
    assert_eq!(plain, "MCP protocol error -1: nothing attached");
}

#[test]
fn a_negotiation_error_renders_its_data_as_the_value_it_arrived_as() {
    let data = serde_json::json!({"token": "TOKEN=secret-value", "count": 3});
    let rendered = format_protocol_error(&protocol_negotiation::ProtocolError {
        code: -32601,
        message: "no such method",
        data: Some(&data),
    });
    assert!(rendered.starts_with("MCP protocol error -32601: no such method; data="));
    assert!(rendered.contains("TOKEN=[redacted]"));
    assert!(rendered.contains("\"count\":3"));
}
