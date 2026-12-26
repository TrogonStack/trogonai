use super::*;

const MODEL: &str = "gpt-4.1-2025-04-14";

#[test]
fn derives_the_exact_chat_completions_endpoint_and_request() {
    assert_eq!(
        chat_completions_uri(BASE_URL).unwrap(),
        "https://api.openai.com/v1/chat/completions".parse::<Uri>().unwrap()
    );
    assert!(chat_completions_uri("https://api.openai.com").is_none());
    let body = serde_json::from_slice::<serde_json::Value>(
        &request_body(MODEL, "hello", 4096, OutputLimitField::MaxCompletionTokens).unwrap(),
    )
    .unwrap();
    assert_eq!(body["model"], MODEL);
    assert_eq!(
        body["messages"][0],
        serde_json::json!({"role":"user","content":"hello"})
    );
    assert_eq!(body["stream"], true);
    assert_eq!(body["max_completion_tokens"], 4096);
    assert!(body.get("max_tokens").is_none());
    assert_eq!(body["stream_options"]["include_usage"], true);
}

#[test]
fn validates_the_selected_output_limit_and_rejects_ambiguous_requests() {
    let valid = serde_json::json!({
        "model": MODEL,
        "messages": [{"role":"user","content":"hello"}],
        "stream": true,
        "max_completion_tokens": 4096,
        "stream_options": {"include_usage": true}
    });
    assert!(validate_request(
        &serde_json::to_vec(&valid).unwrap(),
        MODEL,
        OutputLimitField::MaxCompletionTokens
    ));
    for (choices, admitted) in [
        (serde_json::json!(null), true),
        (serde_json::json!(1), true),
        (serde_json::json!(0), false),
        (serde_json::json!(2), false),
        (serde_json::json!("1"), false),
    ] {
        let mut request = valid.clone();
        request["n"] = choices.clone();
        assert_eq!(
            validate_request(
                &serde_json::to_vec(&request).unwrap(),
                MODEL,
                OutputLimitField::MaxCompletionTokens
            ),
            admitted,
            "n={choices}"
        );
    }
    for invalid in [
        serde_json::json!({"model":MODEL,"messages":[{"role":"user","content":"hello"}],"stream":false,"max_completion_tokens":4096}),
        serde_json::json!({"model":"other","messages":[{"role":"user","content":"hello"}],"stream":true,"max_completion_tokens":4096}),
        serde_json::json!({"model":MODEL,"messages":[],"stream":true,"max_completion_tokens":4096}),
        serde_json::json!({"model":MODEL,"messages":[{"role":"user","content":"hello"}],"stream":true,"max_tokens":4096}),
        serde_json::json!({"model":MODEL,"messages":[{"role":"other","content":"hello"}],"stream":true,"max_completion_tokens":4096}),
        serde_json::json!({"model":MODEL,"messages":[{"role":"assistant","content":"hello"}],"stream":true,"max_completion_tokens":4096}),
        serde_json::json!({"model":MODEL,"messages":[{"role":"user","content":"hello"},{"role":"user","content":"again"}],"stream":true,"max_completion_tokens":4096}),
        serde_json::json!({"model":MODEL,"messages":[{"role":"user"}],"stream":true,"max_completion_tokens":4096}),
    ] {
        assert!(!validate_request(
            &serde_json::to_vec(&invalid).unwrap(),
            MODEL,
            OutputLimitField::MaxCompletionTokens
        ));
    }
}

#[test]
fn verifies_a_finite_completion_with_exact_usage() {
    let valid = serde_json::json!({
        "id":"chatcmpl_fixture",
        "object":"chat.completion",
        "model":MODEL,
        "choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}
    });
    assert!(verify_probe(&serde_json::to_vec(&valid).unwrap(), MODEL, 16));
    for invalid in [
        serde_json::json!({"id":"chatcmpl_fixture","object":"chat.completion","model":MODEL,"choices":[],"usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}}),
        serde_json::json!({"id":"chatcmpl_fixture","object":"chat.completion","model":"other","choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}}),
        serde_json::json!({"id":"chatcmpl_fixture","object":"chat.completion","model":MODEL,"choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"length"}],"usage":{"prompt_tokens":4,"completion_tokens":1,"total_tokens":5}}),
        serde_json::json!({"id":"chatcmpl_fixture","object":"chat.completion","model":MODEL,"choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],"usage":{"prompt_tokens":4,"completion_tokens":17,"total_tokens":21}}),
    ] {
        assert!(!verify_probe(&serde_json::to_vec(&invalid).unwrap(), MODEL, 16));
    }
}

#[test]
fn validates_split_stream_events_and_requires_terminal_done() {
    let body = concat!(
        ": keepalive\n\n",
        "data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4.1-2025-04-14\",\"choices\":[{\"index\":0,\"delta\":{\"role\":\"assistant\",\"content\":\"h\"},\"finish_reason\":null}]}\n\n",
        "data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4.1-2025-04-14\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"i\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4.1-2025-04-14\",\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":1,\"total_tokens\":5}}\n\n",
        "data: [DONE]\n\n"
    );
    let mut validator = StreamValidator::new(MODEL);
    let mut events = Vec::new();
    for chunk in body.as_bytes().chunks(17) {
        events.extend(validator.push(chunk).unwrap());
    }
    validator.finish().unwrap();
    assert_eq!(events.len(), 4);
    assert_eq!(events[0].content.as_deref(), Some("h"));
    assert_eq!(events[1].content.as_deref(), Some("i"));
    assert_eq!(events[1].finish_reason.as_deref(), Some("stop"));
    assert!(events[3].done);
}

#[test]
fn rejects_wrong_model_duplicate_done_and_incomplete_streams() {
    let mut wrong = StreamValidator::new(MODEL);
    assert_eq!(
        wrong.push(
            b"data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"other\",\"choices\":[],\"usage\":{\"prompt_tokens\":4,\"completion_tokens\":1,\"total_tokens\":5}}\n\n",
        ),
        Err(StreamError::Event)
    );
    let mut incomplete = StreamValidator::new(MODEL);
    incomplete
        .push(b"data: {\"id\":\"chatcmpl_fixture\",\"object\":\"chat.completion.chunk\",\"model\":\"gpt-4.1-2025-04-14\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hi\"},\"finish_reason\":\"stop\"}]}\n\n")
        .unwrap();
    assert_eq!(incomplete.finish(), Err(StreamError::Incomplete));
}

#[test]
fn rejects_probe_usage_overflow_without_panicking() {
    let response = serde_json::json!({
        "id":"chatcmpl_fixture",
        "object":"chat.completion",
        "model":MODEL,
        "choices":[{"index":0,"message":{"role":"assistant","content":"OK"},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":u64::MAX,"completion_tokens":1,"total_tokens":0}
    });
    assert!(!verify_probe(&serde_json::to_vec(&response).unwrap(), MODEL, 16));
}

#[test]
fn bounds_unterminated_raw_events() {
    let mut validator = StreamValidator::new(MODEL);
    let oversized = vec![b'x'; MAX_RAW_EVENT_BYTES + 1];
    assert_eq!(validator.push(&oversized), Err(StreamError::Framing));
    assert_eq!(validator.pending.len(), MAX_RAW_EVENT_BYTES);
}

#[test]
fn bounds_terminated_raw_events() {
    let mut pending = vec![b'x'; MAX_RAW_EVENT_BYTES + 1];
    assert_eq!(
        take_event(&mut pending, MAX_RAW_EVENT_BYTES - 1, 2),
        Err(StreamError::Framing)
    );
    assert_eq!(pending.len(), MAX_RAW_EVENT_BYTES + 1);
}
