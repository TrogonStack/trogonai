use super::*;

#[test]
fn admits_only_the_reviewed_messages_endpoint() {
    assert_eq!(
        messages_uri(BASE_URL, "claude-sonnet-4-6").unwrap(),
        "https://api.anthropic.com/v1/messages".parse::<Uri>().unwrap()
    );
    for base_url in [
        "https://api.anthropic.com/",
        "https://api.anthropic.com/v1",
        "https://other.example",
    ] {
        assert!(messages_uri(base_url, "claude-sonnet-4-6").is_none());
    }
    for model in [
        "claude-3-7-sonnet-20250219",
        "claude-sonnet-4-5",
        "claude-internal-20250101",
    ] {
        assert!(messages_uri(BASE_URL, model).is_none(), "{model}");
    }
}

#[test]
fn emits_required_protocol_headers_without_secret_material() {
    let headers = request_headers();
    assert_eq!(headers[CONTENT_TYPE], "application/json");
    assert_eq!(headers[ACCEPT], "text/event-stream");
    assert_eq!(headers["anthropic-version"], VERSION);
    assert!(headers.get("x-api-key").is_none());
    assert!(headers.get("authorization").is_none());
}

#[test]
fn requires_a_matching_streaming_messages_request() {
    let valid = serde_json::json!({
        "model": "claude-sonnet-4-5-20250929",
        "messages": [{"role": "user", "content": "hello"}],
        "max_tokens": 256,
        "stream": true
    });
    assert!(validate_request(
        &serde_json::to_vec(&valid).unwrap(),
        "claude-sonnet-4-5-20250929"
    ));
    for invalid in [
        serde_json::json!({"model":"other","messages":[{"role":"user","content":"hello"}],"max_tokens":256,"stream":true}),
        serde_json::json!({"model":"claude-sonnet-4-5-20250929","messages":[],"max_tokens":256,"stream":true}),
        serde_json::json!({"model":"claude-sonnet-4-5-20250929","messages":[{"role":"user","content":"hello"}],"max_tokens":0,"stream":true}),
        serde_json::json!({"model":"claude-sonnet-4-5-20250929","messages":[{"role":"user","content":"hello"}],"max_tokens":256,"stream":false}),
    ] {
        assert!(!validate_request(
            &serde_json::to_vec(&invalid).unwrap(),
            "claude-sonnet-4-5-20250929"
        ));
    }
}

#[test]
fn bounds_the_validation_probe_and_requires_a_complete_message() {
    let body =
        serde_json::from_slice::<serde_json::Value>(&probe_request("claude-sonnet-4-5-20250929", 16).unwrap()).unwrap();
    assert_eq!(body["model"], "claude-sonnet-4-5-20250929");
    assert_eq!(body["max_tokens"], 16);
    assert_eq!(body["stream"], false);
    assert_eq!(body["messages"][0]["content"], "Reply with OK.");

    let valid = serde_json::json!({
        "id": "msg_fixture",
        "type": "message",
        "role": "assistant",
        "model": "claude-sonnet-4-5-20250929",
        "content": [{"type": "text", "text": "OK"}],
        "stop_reason": "end_turn",
        "stop_sequence": null,
        "usage": {"input_tokens": 3, "output_tokens": 1}
    });
    assert!(verify_probe(
        &serde_json::to_vec(&valid).unwrap(),
        "claude-sonnet-4-5-20250929",
        16
    ));

    for invalid in [
        serde_json::json!({"id":"msg_fixture","type":"message","role":"assistant","model":"other","content":[{"type":"text","text":"OK"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}),
        serde_json::json!({"id":"msg_fixture","type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929","content":[],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}),
        serde_json::json!({"id":"msg_fixture","type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929","content":[{"type":"text","text":"OK"}],"stop_reason":"max_tokens","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":1}}),
        serde_json::json!({"id":"msg_fixture","type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929","content":[{"type":"text","text":"OK"}],"stop_reason":"end_turn","stop_sequence":null,"usage":{"input_tokens":3,"output_tokens":17}}),
    ] {
        assert!(!verify_probe(
            &serde_json::to_vec(&invalid).unwrap(),
            "claude-sonnet-4-5-20250929",
            16
        ));
    }
}

#[test]
fn validates_message_stream_completion_and_rejects_incomplete_or_error_events() {
    let start = concat!(
        ": keepalive\n\n",
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"type":"message","role":"assistant","model":"claude-sonnet-4-5-20250929"}}"#,
        "\n\n"
    );
    let stop = "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n";
    let mut validator = StreamValidator::new("claude-sonnet-4-5-20250929");
    validator.push(format!("{start}{stop}").as_bytes()).unwrap();
    validator.finish().unwrap();

    let mut incomplete = StreamValidator::new("claude-sonnet-4-5-20250929");
    incomplete.push(start.as_bytes()).unwrap();
    assert_eq!(incomplete.finish(), Err(StreamError::Incomplete));

    let mut failed = StreamValidator::new("claude-sonnet-4-5-20250929");
    failed.push(start.as_bytes()).unwrap();
    assert_eq!(
        failed.push(b"event: error\ndata: {\"type\":\"error\",\"error\":{}}\n\n"),
        Err(StreamError::Event)
    );
}
