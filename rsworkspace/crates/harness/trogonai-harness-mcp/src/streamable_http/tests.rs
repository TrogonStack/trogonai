use super::*;
use std::cell::RefCell;

fn schema(json: &str) -> String {
    json.to_owned()
}

#[test]
fn a_schema_with_no_annotations_projects_nothing() {
    let json = schema(r#"{"type":"object","properties":{"query":{"type":"string"}}}"#);
    validate_tool_input_schema_headers(&json).expect("nothing is annotated");
    let params: Value = serde_json::from_str(r#"{"arguments":{"query":"hi"}}"#).expect("the params are valid JSON");
    let headers =
        projected_headers(&json, params.as_object().expect("the params are an object")).expect("nothing projects");
    assert!(headers.is_empty());
}

#[test]
fn an_annotation_outside_properties_is_refused() {
    let json = schema(r#"{"type":"object","x-mcp-header":"Trace"}"#);
    assert_eq!(
        validate_tool_input_schema_headers(&json),
        Err(SchemaError::InvalidHeaderAnnotationPlacement)
    );

    let buried = schema(r#"{"type":"object","examples":[{"x-mcp-header":"Trace"}]}"#);
    assert_eq!(
        validate_tool_input_schema_headers(&buried),
        Err(SchemaError::InvalidHeaderAnnotationPlacement)
    );
}

#[test]
fn an_annotation_naming_something_that_is_not_a_header_is_refused() {
    let json = schema(r#"{"properties":{"trace":{"type":"string","x-mcp-header":"bad header"}}}"#);
    assert_eq!(
        validate_tool_input_schema_headers(&json),
        Err(SchemaError::InvalidHeaderAnnotationName)
    );
}

#[test]
fn an_annotation_on_an_unprojectable_type_is_refused() {
    let object_typed = schema(r#"{"properties":{"trace":{"type":"object","x-mcp-header":"Trace"}}}"#);
    assert_eq!(
        validate_tool_input_schema_headers(&object_typed),
        Err(SchemaError::InvalidHeaderAnnotationType)
    );

    let untyped = schema(r#"{"properties":{"trace":{"x-mcp-header":"Trace"}}}"#);
    assert_eq!(
        validate_tool_input_schema_headers(&untyped),
        Err(SchemaError::InvalidHeaderAnnotationType)
    );
}

#[test]
fn a_type_hiding_behind_a_reference_is_not_the_type_it_claims() {
    for combinator in ["$ref", "allOf", "anyOf", "oneOf"] {
        let json = format!(r#"{{"properties":{{"trace":{{"type":"string","x-mcp-header":"Trace","{combinator}":"#)
            + r#"{}}}}"#;
        assert_eq!(
            validate_tool_input_schema_headers(&json),
            Err(SchemaError::InvalidHeaderAnnotationType),
            "{combinator}"
        );
    }
}

#[test]
fn two_properties_cannot_claim_one_header() {
    let json = schema(
        r#"{"properties":{"a":{"type":"string","x-mcp-header":"Trace"},"b":{"type":"string","x-mcp-header":"trace"}}}"#,
    );
    assert_eq!(
        validate_tool_input_schema_headers(&json),
        Err(SchemaError::DuplicateHeaderAnnotation)
    );
}

#[test]
fn an_annotated_argument_travels_as_a_header() {
    let json = schema(
        r#"{"properties":{"trace":{"type":"string","x-mcp-header":"Trace"},"count":{"type":"integer","x-mcp-header":"Count"},"live":{"type":"boolean","x-mcp-header":"Live"}}}"#,
    );
    let params: Value = serde_json::from_str(r#"{"arguments":{"trace":"abc","count":7,"live":false}}"#)
        .expect("the params are valid JSON");
    let headers =
        projected_headers(&json, params.as_object().expect("the params are an object")).expect("everything projects");
    assert_eq!(headers.len(), 3);
    assert_eq!(headers[0].name, "Mcp-Param-Trace");
    assert_eq!(headers[0].value, "abc");
    assert_eq!(headers[1].value, "7");
    assert_eq!(headers[2].value, "false");
}

#[test]
fn an_argument_that_is_absent_or_null_projects_nothing() {
    let json = schema(r#"{"properties":{"trace":{"type":"string","x-mcp-header":"Trace"}}}"#);
    for arguments in [r#"{"arguments":{}}"#, r#"{"arguments":{"trace":null}}"#] {
        let params: Value = serde_json::from_str(arguments).expect("the params are valid JSON");
        let headers =
            projected_headers(&json, params.as_object().expect("the params are an object")).expect("nothing projects");
        assert!(headers.is_empty(), "{arguments}");
    }
}

#[test]
fn an_argument_of_the_wrong_type_is_refused_rather_than_coerced() {
    let json = schema(r#"{"properties":{"count":{"type":"integer","x-mcp-header":"Count"}}}"#);
    let params: Value = serde_json::from_str(r#"{"arguments":{"count":"7"}}"#).expect("the params are valid JSON");
    assert_eq!(
        projected_headers(&json, params.as_object().expect("an object")),
        Err(SchemaError::InvalidProjectedHeaderValue)
    );
}

#[test]
fn an_integer_that_cannot_survive_the_round_trip_is_refused() {
    let json = schema(r#"{"properties":{"count":{"type":"integer","x-mcp-header":"Count"}}}"#);
    let params: Value =
        serde_json::from_str(r#"{"arguments":{"count":9007199254740992}}"#).expect("the params are valid JSON");
    assert_eq!(
        projected_headers(&json, params.as_object().expect("an object")),
        Err(SchemaError::InvalidProjectedHeaderValue)
    );
}

#[test]
fn a_nested_annotation_projects_from_a_nested_argument() {
    let json = schema(
        r#"{"properties":{"outer":{"type":"object","properties":{"trace":{"type":"string","x-mcp-header":"Trace"}}}}}"#,
    );
    let params: Value =
        serde_json::from_str(r#"{"arguments":{"outer":{"trace":"deep"}}}"#).expect("the params are valid JSON");
    let headers = projected_headers(&json, params.as_object().expect("an object")).expect("the nested header projects");
    assert_eq!(headers.len(), 1);
    assert_eq!(headers[0].value, "deep");
}

#[test]
fn a_nested_annotation_under_an_unwalkable_argument_is_refused() {
    let json = schema(
        r#"{"properties":{"outer":{"type":"object","properties":{"trace":{"type":"string","x-mcp-header":"Trace"}}}}}"#,
    );
    let params: Value =
        serde_json::from_str(r#"{"arguments":{"outer":"not an object"}}"#).expect("the params are valid JSON");
    assert_eq!(
        projected_headers(&json, params.as_object().expect("an object")),
        Err(SchemaError::InvalidProjectedHeaderValue)
    );
}

#[test]
fn arguments_that_are_not_an_object_are_refused() {
    let json = schema(r#"{"properties":{}}"#);
    let params: Value = serde_json::from_str(r#"{"arguments":[]}"#).expect("the params are valid JSON");
    assert_eq!(
        projected_headers(&json, params.as_object().expect("an object")),
        Err(SchemaError::InvalidToolArguments)
    );
}

#[test]
fn a_value_that_would_break_framing_is_escaped() {
    assert!(!needs_header_encoding("plain"));
    assert_eq!(encode_header_value("plain"), "plain");

    for value in [" leading", "trailing ", "\ttab", "new\nline", "café"] {
        assert!(needs_header_encoding(value), "{value}");
        let encoded = encode_header_value(value);
        assert!(encoded.starts_with("=?base64?"), "{value}");
        assert!(encoded.ends_with("?="), "{value}");
    }
}

#[test]
fn a_value_that_already_looks_escaped_is_escaped_again() {
    let encoded = encode_header_value("=?base64?abc?=");
    assert_ne!(encoded, "=?base64?abc?=");
    assert!(encoded.starts_with("=?base64?"));
}

#[test]
fn a_content_type_is_read_without_its_parameters() {
    assert_eq!(
        parse_media_type("application/json; charset=utf-8"),
        Some(MediaType::Json)
    );
    assert_eq!(parse_media_type("  TEXT/Event-Stream  "), Some(MediaType::Sse));
    assert_eq!(parse_media_type("text/plain"), None);
}

fn parse_stream(chunks: &[&str], max_event_bytes: usize) -> Vec<SseEvent> {
    let mut parser = SseParser::new(64 * 1024, max_event_bytes, MAX_SSE_EVENTS);
    let mut events = Vec::new();
    for chunk in chunks {
        parser.feed(chunk.as_bytes(), &mut events).expect("the stream parses");
    }
    parser.finish().expect("the stream ended cleanly");
    events
}

#[test]
fn an_event_is_whatever_its_data_lines_say() {
    let events = parse_stream(&["data: one\n\n"], 1024);
    assert_eq!(events, vec![SseEvent { data: "one".to_owned() }]);
}

#[test]
fn continuation_lines_are_joined_by_newlines() {
    let events = parse_stream(&["data: one\ndata: two\n\n"], 1024);
    assert_eq!(events[0].data, "one\ntwo");
}

#[test]
fn every_line_ending_ends_one_line() {
    for ending in ["\n", "\r", "\r\n"] {
        let stream = format!("data: one{ending}{ending}");
        let events = parse_stream(&[&stream], 1024);
        assert_eq!(events.len(), 1, "{ending:?}");
        assert_eq!(events[0].data, "one", "{ending:?}");
    }
}

#[test]
fn a_line_ending_split_across_chunks_still_ends_one_line() {
    let events = parse_stream(&["data: one\r", "\n\r\n"], 1024);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, "one");
}

#[test]
fn comments_and_unknown_fields_are_ignored() {
    let events = parse_stream(&[": keep alive\nevent: message\nid: 7\ndata: one\n\n"], 1024);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].data, "one");
}

#[test]
fn a_stream_that_ends_inside_an_event_is_broken() {
    let mut parser = SseParser::new(1024, 1024, 8);
    let mut events = Vec::new();
    parser.feed(b"data: half\n", &mut events).expect("the chunk parses");
    assert_eq!(parser.finish(), Err(SseParseError::BrokenSseStream));
    assert!(events.is_empty());
}

#[test]
fn a_stream_past_its_ceilings_is_refused_while_it_arrives() {
    let mut parser = SseParser::new(4, 1024, 8);
    assert_eq!(
        parser.feed(b"data: much too long\n\n", &mut Vec::new()),
        Err(SseParseError::ResponseTooLarge)
    );

    let mut parser = SseParser::new(1024, 4, 8);
    assert_eq!(
        parser.feed(b"data: much too long\n\n", &mut Vec::new()),
        Err(SseParseError::SseEventTooLarge)
    );

    let mut parser = SseParser::new(1024, 1024, 1);
    let mut events = Vec::new();
    assert_eq!(
        parser.feed(b"data: one\n\ndata: two\n\n", &mut events),
        Err(SseParseError::TooManySseEvents)
    );
}

#[derive(Default)]
struct Recorder {
    progress: RefCell<Vec<f64>>,
    notifications: RefCell<Vec<String>>,
}

impl ProgressSink for Recorder {
    fn report(&self, update: &Progress) {
        self.progress.borrow_mut().push(update.progress);
    }
}

impl NotificationSink for Recorder {
    fn notify(&self, notification: &Value) {
        self.notifications.borrow_mut().push(notification.to_string());
    }
}

fn sinks(recorder: &Recorder) -> EventSinks<'_> {
    EventSinks {
        progress: Some(recorder),
        notifications: Some(recorder),
    }
}

#[test]
fn an_event_carrying_the_answer_is_the_final_one() {
    let recorder = Recorder::default();
    assert_eq!(
        classify_sse_event(r#"{"jsonrpc":"2.0","id":4,"result":{}}"#, 4, sinks(&recorder)),
        Ok(SseOutcome::Final)
    );
}

#[test]
fn an_event_answering_another_request_ends_the_call() {
    let recorder = Recorder::default();
    assert_eq!(
        classify_sse_event(r#"{"jsonrpc":"2.0","id":9,"result":{}}"#, 4, sinks(&recorder)),
        Err(SseEventError::MismatchedResponseId)
    );
}

#[test]
fn a_request_from_the_server_is_not_answered_on_this_stream() {
    let recorder = Recorder::default();
    assert_eq!(
        classify_sse_event(
            r#"{"jsonrpc":"2.0","id":4,"method":"sampling/createMessage"}"#,
            4,
            sinks(&recorder)
        ),
        Err(SseEventError::UnsupportedServerRequest)
    );
}

#[test]
fn a_notification_reaches_the_sink() {
    let recorder = Recorder::default();
    assert_eq!(
        classify_sse_event(
            r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#,
            4,
            sinks(&recorder)
        ),
        Ok(SseOutcome::Notification)
    );
    assert_eq!(recorder.notifications.borrow().len(), 1);
}

#[test]
fn progress_for_this_request_reaches_the_sink() {
    let recorder = Recorder::default();
    assert_eq!(
        classify_sse_event(
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":4,"progress":0.5,"total":1,"message":"half"}}"#,
            4,
            sinks(&recorder)
        ),
        Ok(SseOutcome::Progress)
    );
    assert_eq!(*recorder.progress.borrow(), vec![0.5]);
}

#[test]
fn progress_for_another_request_is_only_a_notification() {
    let recorder = Recorder::default();
    assert_eq!(
        classify_sse_event(
            r#"{"jsonrpc":"2.0","method":"notifications/progress","params":{"progressToken":9,"progress":0.5}}"#,
            4,
            sinks(&recorder)
        ),
        Ok(SseOutcome::Notification)
    );
    assert!(recorder.progress.borrow().is_empty());
}

#[test]
fn an_event_that_is_not_json_rpc_is_refused() {
    let recorder = Recorder::default();
    for data in ["not json", "[]", r#"{"jsonrpc":"1.0","id":4,"result":{}}"#, "{}"] {
        assert_eq!(
            classify_sse_event(data, 4, sinks(&recorder)),
            Err(SseEventError::InvalidSseEvent),
            "{data}"
        );
    }
}

#[test]
fn a_final_body_has_to_answer_the_request_that_was_sent() {
    assert_eq!(
        validate_final_response(r#"{"jsonrpc":"2.0","id":4,"result":{}}"#, 4, false),
        Ok(())
    );
    assert_eq!(
        validate_final_response(r#"{"jsonrpc":"2.0","id":5,"result":{}}"#, 4, false),
        Err(ResponseError::MismatchedResponseId)
    );
    assert_eq!(
        validate_final_response(r#"{"jsonrpc":"2.0","id":4}"#, 4, false),
        Err(ResponseError::InvalidJsonResponse)
    );
}

#[test]
fn a_null_id_error_is_only_accepted_while_discovering() {
    let body = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32601}}"#;
    assert_eq!(validate_final_response(body, 4, true), Ok(()));
    assert_eq!(
        validate_final_response(body, 4, false),
        Err(ResponseError::MismatchedResponseId)
    );

    let result_body = r#"{"jsonrpc":"2.0","id":null,"result":{}}"#;
    assert_eq!(
        validate_final_response(result_body, 4, true),
        Err(ResponseError::MismatchedResponseId)
    );
}

#[test]
fn modern_response_framing_isolates_only_known_content_length_bodies() {
    assert_eq!(
        mcp_response_body_framing(false, Some(42)),
        McpResponseBodyFraming::ContentLength
    );
    assert_eq!(mcp_response_body_framing(false, None), McpResponseBodyFraming::Standard);
    assert_eq!(
        mcp_response_body_framing(true, Some(42)),
        McpResponseBodyFraming::Standard
    );
}

#[test]
fn legacy_discovery_compatibility_errors_are_recognized() {
    let gitmcp = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"Bad Request: Mcp-Session-Id header is required"}}"#;
    let parsed: Value = serde_json::from_str(gitmcp).expect("valid json");
    assert!(is_legacy_discovery_compatibility_error(
        parsed.as_object().expect("object")
    ));

    let unrelated = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"Session expired"}}"#;
    let parsed: Value = serde_json::from_str(unrelated).expect("valid json");
    assert!(!is_legacy_discovery_compatibility_error(
        parsed.as_object().expect("object")
    ));
}

#[test]
fn modern_json_responses_are_bounded_and_retain_request_ownership() {
    let payload = r#"{"jsonrpc":"2.0","id":7,"result":{"ok":true}}"#;
    assert_eq!(
        read_json_response_classified(payload, 7, payload.len(), false),
        Ok((payload.to_owned(), AuthRejection::None))
    );
    assert_eq!(
        read_json_response_classified(payload, 7, payload.len() - 1, false),
        Err(PostError::ResponseTooLarge)
    );
    assert_eq!(
        read_json_response_classified(r#"{"jsonrpc":"2.0","id":8,"result":{}}"#, 7, 128, false),
        Err(PostError::Response(ResponseError::MismatchedResponseId))
    );

    let sdk_error = r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32000,"message":"Server not initialized"}}"#;
    assert_eq!(
        read_json_response_classified(sdk_error, 7, sdk_error.len(), true),
        Ok((sdk_error.to_owned(), AuthRejection::None))
    );
    assert_eq!(
        read_json_response_classified(sdk_error, 7, sdk_error.len(), false),
        Err(PostError::Response(ResponseError::MismatchedResponseId))
    );

    let mongodb_session_error = r#"{"jsonrpc":"2.0","error":{"code":-32004,"message":"invalid request"}}"#;
    assert_eq!(
        read_json_response_classified(mongodb_session_error, 7, mongodb_session_error.len(), true),
        Ok((mongodb_session_error.to_owned(), AuthRejection::None))
    );

    let unrelated_missing_id = r#"{"jsonrpc":"2.0","error":{"code":-32601,"message":"Method not found"}}"#;
    assert_eq!(
        read_json_response_classified(unrelated_missing_id, 7, unrelated_missing_id.len(), true),
        Err(PostError::Response(ResponseError::InvalidJsonResponse))
    );
}

#[test]
fn discovery_recognizes_bounded_authorization_error_documents() {
    let unauthorized = r#"{"error":401,"reason":"Unauthorized","detail":"You are not authorized for this resource."}"#;
    assert_eq!(
        discovery_authentication_rejection(unauthorized),
        AuthRejection::Unauthorized
    );
    assert_eq!(
        read_json_response_classified(unauthorized, 7, unauthorized.len(), true),
        Ok((unauthorized.to_owned(), AuthRejection::Unauthorized))
    );
    assert_eq!(
        discovery_authentication_rejection(r#"{"error":403,"reason":"Forbidden","detail":"Insufficient scope."}"#),
        AuthRejection::InsufficientScope
    );
    assert_eq!(
        discovery_authentication_rejection(r#"{"error":401,"reason":"not an authorization response"}"#),
        AuthRejection::None
    );
    assert_eq!(discovery_authentication_rejection("not json"), AuthRejection::None);
}

#[test]
fn plain_text_is_only_accepted_for_legacy_discovery_version_errors() {
    assert!(is_plain_text_media_type("text/plain"));
    assert!(is_plain_text_media_type("text/plain; charset=utf-8"));
    assert!(!is_plain_text_media_type("application/json"));
}

fn modern_body(method: &str, extra: &str) -> Value {
    let text = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"{method}","params":{{"_meta":{{"io.modelcontextprotocol/protocolVersion":"{PROTOCOL_VERSION}","io.modelcontextprotocol/clientInfo":{{"name":"trogonai","version":"1"}},"io.modelcontextprotocol/clientCapabilities":{{}}}}{extra}}}}}"#
    );
    serde_json::from_str(&text).expect("the body is valid JSON")
}

#[test]
fn a_modern_request_names_its_method_and_its_tool() {
    let listing = modern_body("tools/list", "");
    assert_eq!(
        modern_request_info(&listing),
        Ok(RequestInfo {
            id: 1,
            method: "tools/list",
            name: None
        })
    );

    let call = modern_body("tools/call", r#","name":"docs__read""#);
    assert_eq!(
        modern_request_info(&call).expect("the call is well formed").name,
        Some("docs__read")
    );
}

#[test]
fn a_request_missing_anything_the_protocol_requires_is_not_a_modern_request() {
    let bodies = [
        r#"{"jsonrpc":"1.0","id":1,"method":"tools/list","params":{"_meta":{}}}"#,
        r#"{"jsonrpc":"2.0","method":"tools/list","params":{"_meta":{}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"","params":{"_meta":{}}}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
    ];
    for body in bodies {
        let value: Value = serde_json::from_str(body).expect("valid JSON");
        assert_eq!(modern_request_info(&value), Err(InvalidModernRequestError), "{body}");
    }
}

#[test]
fn a_request_naming_another_protocol_version_is_refused() {
    let text = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"1999-01-01","io.modelcontextprotocol/clientInfo":{"name":"trogonai","version":"1"},"io.modelcontextprotocol/clientCapabilities":{}}}}"#;
    let value: Value = serde_json::from_str(text).expect("valid JSON");
    assert_eq!(modern_request_info(&value), Err(InvalidModernRequestError));
}

#[test]
fn a_tools_call_without_a_name_is_refused() {
    let call = modern_body("tools/call", "");
    assert_eq!(modern_request_info(&call), Err(InvalidModernRequestError));
}
