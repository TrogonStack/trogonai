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
    assert!(validate_request(br#"{"contents":[{"parts":[{"text":"hello"}]}]}"#));
    assert!(!validate_request(br#"{}"#));
    assert!(!validate_request(br#"{"contents":[]}"#));
    assert!(!validate_request(br#"{"contents":[{"parts":[{"inlineData":"bad"}]}]}"#));
}
