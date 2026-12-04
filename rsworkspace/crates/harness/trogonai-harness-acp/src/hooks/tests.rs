use serde_json::json;
use trogonai_harness_types::{ToolCallId, ToolName};

use super::*;

fn options(capture: bool) -> HookOptions {
    HookOptions::from_params(Some(
        &json!({"_meta": {"trogonai": {"hooks": {"captureContent": capture}}}}),
    ))
    .expect("valid options")
    .expect("opted in")
}

#[test]
fn content_is_cut_at_a_character_boundary_and_marked_truncated() {
    let arguments = "é".repeat(MAX_CONTENT_BYTES);
    let event = SessionEvent::ToolStarted {
        call_id: ToolCallId::new("c").expect("valid id"),
        tool_name: ToolName::new("t").expect("valid name"),
        arguments_json: Some(arguments),
    };

    let fields = project(&event, options(true), None).expect("a projection");

    let kept = fields["argumentsJson"].as_str().expect("captured text");
    assert!(kept.len() <= MAX_CONTENT_BYTES);
    assert_eq!(fields["truncated"], true);
}

#[test]
fn content_is_absent_unless_requested() {
    let event = SessionEvent::Error {
        message: "secret".to_owned(),
    };

    let fields = project(&event, options(false), None).expect("a projection");

    assert!(fields.get("message").is_none());
    assert!(fields.get("truncated").is_none());
}

#[test]
fn omitted_or_malformed_options_are_told_apart() {
    assert_eq!(HookOptions::from_params(Some(&json!({}))), Ok(None));
    assert_eq!(
        HookOptions::from_params(Some(&json!({"_meta": {"trogonai": {"hooks": true}}}))),
        Err(HookOptionsError::NotAnObject)
    );
}

#[test]
fn the_acknowledgement_is_spelled_byte_for_byte_as_it_always_was() {
    let options = HookOptions { capture_content: true };
    assert_eq!(
        options.acknowledgement().to_string(),
        r#"{"version":1,"captureContent":true}"#
    );
    let options = HookOptions { capture_content: false };
    assert_eq!(
        options.acknowledgement().to_string(),
        r#"{"version":1,"captureContent":false}"#
    );
}

#[test]
fn reported_usage_keeps_its_key_order_and_spells_a_missing_count_as_null() {
    let usage = UsageFields {
        input_tokens: Some(12),
        output_tokens: None,
        cache_read_tokens: Some(0),
        cache_write_tokens: None,
        reasoning_tokens: Some(u64::MAX),
    };
    assert_eq!(
        val(&usage).to_string(),
        r#"{"inputTokens":12,"outputTokens":null,"cacheReadTokens":0,"cacheWriteTokens":null,"reasoningTokens":18446744073709551615}"#
    );
}
