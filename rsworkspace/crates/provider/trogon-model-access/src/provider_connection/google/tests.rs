use super::*;

#[test]
fn derives_only_the_reviewed_generate_content_endpoints() {
    assert_eq!(
        generate_content_uri(BASE_URL, "gemini-2.5-flash").unwrap(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
            .parse::<Uri>()
            .unwrap()
    );
    assert_eq!(
        stream_generate_content_uri(BASE_URL, "gemini-2.5-flash").unwrap(),
        "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:streamGenerateContent?alt=sse"
            .parse::<Uri>()
            .unwrap()
    );
    for (base_url, model) in [
        ("https://generativelanguage.googleapis.com", "gemini-2.5-flash"),
        (BASE_URL, "gemini/other"),
        (BASE_URL, "other-model"),
    ] {
        assert!(generate_content_uri(base_url, model).is_none());
        assert!(stream_generate_content_uri(base_url, model).is_none());
    }
}

#[test]
fn bounds_the_probe_and_rejects_unproven_responses() {
    let body: serde_json::Value = serde_json::from_slice(&probe_request(16).unwrap()).unwrap();
    assert_eq!(body["contents"][0]["role"], "user");
    assert_eq!(body["contents"][0]["parts"][0]["text"], "Reply with OK.");
    assert_eq!(body["generationConfig"]["maxOutputTokens"], 16);

    let valid = serde_json::json!({
        "candidates":[{"content":{"role":"model","parts":[{"text":"OK"}]},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}
    });
    assert!(verify_probe(&serde_json::to_vec(&valid).unwrap(), 16));
    for invalid in [
        serde_json::json!({"candidates":[],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}}),
        serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":"OK"}]},"finishReason":"MAX_TOKENS"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1}}),
        serde_json::json!({"candidates":[{"content":{"role":"model","parts":[{"text":"OK"}]},"finishReason":"STOP"}],"usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":17}}),
    ] {
        assert!(!verify_probe(&serde_json::to_vec(&invalid).unwrap(), 16));
    }

    let thinking = serde_json::json!({
        "candidates":[{"content":{"role":"model","parts":[{"text":"OK"}]},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":1,"thoughtsTokenCount":20}
    });
    let reply = decode_response(&serde_json::to_vec(&thinking).unwrap(), 21).unwrap();
    assert_eq!(reply.output_tokens, 21);
    assert!(!verify_probe(&serde_json::to_vec(&thinking).unwrap(), 20));

    let overflow = serde_json::json!({
        "candidates":[{"content":{"role":"model","parts":[{"text":"OK"}]},"finishReason":"STOP"}],
        "usageMetadata":{"promptTokenCount":3,"candidatesTokenCount":4294967295u64,"thoughtsTokenCount":1}
    });
    assert!(!verify_probe(&serde_json::to_vec(&overflow).unwrap(), u8::MAX));
}

#[test]
fn admits_only_content_parts_with_text() {
    let valid = request_body("hello", PRIMARY_MAX_OUTPUT_TOKENS).unwrap();
    assert!(validate_request(&valid));
    let mut invalid: serde_json::Value = serde_json::from_slice(&valid).unwrap();
    for (path, value) in [
        ("/contents/0/role", serde_json::json!("model")),
        ("/contents/0/parts/0/text", serde_json::json!("  ")),
        ("/generationConfig/maxOutputTokens", serde_json::json!(0)),
    ] {
        let mut request = serde_json::from_slice::<serde_json::Value>(&valid).unwrap();
        *request.pointer_mut(path).unwrap() = value;
        assert!(!validate_request(&serde_json::to_vec(&request).unwrap()), "{path}");
    }
    invalid["contents"].as_array_mut().unwrap().push(serde_json::json!({
        "role": "user",
        "parts": [{"text": "again"}]
    }));
    assert!(!validate_request(&serde_json::to_vec(&invalid).unwrap()));
    invalid = serde_json::from_slice(&valid).unwrap();
    invalid["extra"] = serde_json::json!(true);
    assert!(!validate_request(&serde_json::to_vec(&invalid).unwrap()));
}

#[test]
fn validates_a_split_stream_and_requires_a_successful_terminal_candidate() {
    let body = concat!(
        ": keepalive\n\n",
        "data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\"}]}}]}\n\n",
        "data: {\"candidates\":[{\"finishReason\":\"STOP\"}]}\n\n"
    );
    let mut validator = StreamValidator::new();
    for chunk in body.as_bytes().chunks(13) {
        validator.push(chunk).unwrap();
    }
    validator.finish().unwrap();

    let mut incomplete = StreamValidator::new();
    incomplete
        .push(b"data: {\"candidates\":[{\"content\":{\"role\":\"model\",\"parts\":[{\"text\":\"hi\"}]}}]}\n\n")
        .unwrap();
    assert_eq!(incomplete.finish(), Err(StreamError::Incomplete));

    let mut failed = StreamValidator::new();
    assert_eq!(
        failed.push(b"data: {\"candidates\":[{\"finishReason\":\"MAX_TOKENS\"}]}\n\n"),
        Err(StreamError::Event)
    );
}

#[test]
fn bounds_unterminated_stream_events() {
    let mut validator = StreamValidator::new();
    let oversized = vec![b'x'; MAX_RAW_EVENT_BYTES + 1];
    assert_eq!(validator.push(&oversized), Err(StreamError::Framing));
}
