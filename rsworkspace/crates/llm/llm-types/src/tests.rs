use super::*;

#[test]
fn llm_subject_for_account_none_returns_bare() {
    assert_eq!(
        llm_subject_for_account(LLM_REQUEST_ANTHROPIC, None),
        LLM_REQUEST_ANTHROPIC
    );
}

#[test]
fn llm_subject_for_account_empty_returns_bare() {
    assert_eq!(
        llm_subject_for_account(LLM_REQUEST_ANTHROPIC, Some("")),
        LLM_REQUEST_ANTHROPIC
    );
}

#[test]
fn llm_subject_for_account_inserts_id() {
    assert_eq!(
        llm_subject_for_account(LLM_REQUEST_ANTHROPIC, Some("ws1")),
        "llm.ws1.request.prompt.anthropic"
    );
}

#[test]
fn stream_chunk_roundtrip() {
    let chunk = LlmStreamChunk {
        text: "hello".into(),
        done: false,
        full_text: None,
        error: None,
    };
    let json = serde_json::to_string(&chunk).unwrap();
    let back: LlmStreamChunk = serde_json::from_str(&json).unwrap();
    assert_eq!(back.text, "hello");
    assert!(!back.done);
}

#[test]
fn stream_chunk_done_with_full_text() {
    let chunk = LlmStreamChunk {
        text: String::new(),
        done: true,
        full_text: Some("full response".into()),
        error: None,
    };
    let json = serde_json::to_string(&chunk).unwrap();
    assert!(json.contains("\"done\":true"));
    assert!(json.contains("full_text"));
}

#[test]
fn prompt_request_roundtrip() {
    let req = LlmPromptRequest {
        messages: vec![LlmMessage {
            role: "user".into(),
            content: serde_json::Value::String("hi".into()),
        }],
        system: Some("Be concise".into()),
        model: Some("claude-sonnet-4-6".into()),
        max_tokens: 1024,
        stream_inbox: "_INBOX.abc123".into(),
    };
    let json = serde_json::to_string(&req).unwrap();
    let back: LlmPromptRequest = serde_json::from_str(&json).unwrap();
    assert_eq!(back.stream_inbox, "_INBOX.abc123");
    assert_eq!(back.max_tokens, 1024);
    assert_eq!(back.messages[0].role, "user");
}
