use serde_json::json;

use super::*;

const MODEL: &str = "claude-sonnet-4-6";

#[test]
fn requires_pinned_claude_versions() {
    for model in [
        "claude-opus-4-20250514",
        "claude-sonnet-4-5-20250929",
        "claude-haiku-4-5-20251001",
        MODEL,
        "claude-opus-5",
        "claude-fable-5-2",
    ] {
        assert!(valid_model(model), "{model}");
    }
    for model in [
        "",
        "claude",
        "claude-sonnet",
        "claude-sonnet-latest",
        "claude-sonnet-4",
        "claude-sonnet-4-5",
        "claude-sonnet-4-5-20250229",
        "claude-sonnet-4-6-20260101",
        "claude-sonnet-4-06",
        "claude-sonnet-4-6-",
        "claude-sonnet-4-6 ",
        "claude-sonnet-5-+1",
        "claude-haiku-4-5-2025💬",
        "anthropic/claude-sonnet-4-6",
        "claude-unknown-4-6",
    ] {
        assert!(!valid_model(model), "{model}");
    }
}

#[test]
fn encodes_one_user_message_with_a_bounded_output() {
    let body = request_body(MODEL, "say \"hi\"\n").unwrap();
    assert_eq!(body, br#"{"model":"claude-sonnet-4-6","messages":[{"role":"user","content":"say \"hi\"\n"}],"stream":false,"max_tokens":4096}"#);
}

fn reply() -> Value {
    json!({
        "type": "message",
        "role": "assistant",
        "model": MODEL,
        "stop_reason": "end_turn",
        "content": [{"type": "text", "text": "hello"}],
        "usage": {"input_tokens": 3, "output_tokens": 1}
    })
}

#[test]
fn reports_complete_text_and_counts_cached_input_once() {
    let mut response = reply();
    let done = decode_response(&response, MODEL).unwrap();
    assert_eq!(done.finish_reason, Some(FinishReason::Stop));
    assert_eq!(done.content.as_deref(), Some("hello"));
    assert_eq!(done.usage.input_tokens, Some(3));
    assert_eq!(done.usage.output_tokens, Some(1));
    assert_eq!(done.usage.cache_read_tokens, None);

    response["usage"]["cache_creation_input_tokens"] = json!(4);
    response["usage"]["cache_read_input_tokens"] = json!(7);
    let usage = decode_response(&response, MODEL).unwrap().usage;
    assert_eq!(usage.input_tokens, Some(14));
    assert_eq!(usage.cache_write_tokens, Some(4));
    assert_eq!(usage.cache_read_tokens, Some(7));
}

#[test]
fn rejects_partial_ambiguous_or_inconsistent_responses() {
    for (field, value) in [
        ("model", json!("claude-opus-5")),
        ("role", json!("user")),
        ("type", json!("error")),
        ("stop_reason", json!("max_tokens")),
        ("stop_sequence", json!("end")),
        ("error", json!({})),
        ("content", json!([])),
        ("content", json!([{"type":"tool_use","text":"hello"}])),
        ("content", json!([{"type":"text","text":" "}])),
        (
            "content",
            json!([{"type":"text","text":"a"},{"type":"text","text":"b"}]),
        ),
        (
            "content",
            json!([{"type":"text","text":"x".repeat(PRIMARY_MAX_TEXT_BYTES + 1)}]),
        ),
        ("usage", json!([3, 1, null, null])),
        ("usage", json!({"input_tokens":3})),
        (
            "usage",
            json!({"input_tokens":3,"output_tokens":PRIMARY_MAX_OUTPUT_TOKENS + 1}),
        ),
        ("usage", json!({"input_tokens":3,"output_tokens":-1})),
        (
            "usage",
            json!({"input_tokens":u64::MAX,"output_tokens":1,"cache_read_input_tokens":1}),
        ),
    ] {
        let mut response = reply();
        response[field] = value;
        assert!(decode_response(&response, MODEL).is_none(), "{field}");
    }
}
