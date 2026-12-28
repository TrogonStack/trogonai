use super::*;

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGP4z8DwHwAFAAH/iZk9HQAAAABJRU5ErkJggg==";

#[test]
fn a_valid_host_image_frame_becomes_a_rich_outcome() {
    let frame =
        format!(r#"{{"text":"screenshot ready","images":[{{"type":"image","data":"{PNG}","mimeType":"image/png"}}]}}"#);
    let outcome = parse_rich_result(&frame, OutputLimit::DEFAULT, false).expect("valid");
    assert_eq!(outcome.content, "screenshot ready");
    assert_eq!(outcome.images.len(), 1);
    assert!(!outcome.is_error);
}

#[test]
fn rich_text_limit_counts_decoded_utf8_bytes_only() {
    let frame = format!(r#"{{"text":"a\u00e9","images":[{{"type":"image","data":"{PNG}","mimeType":"image/png"}}]}}"#);
    let strict =
        |max_bytes| parse_rich_result_with_policy(&frame, OutputLimit { max_bytes }, false, RichTextOverflow::Reject);
    let exact = strict(3).expect("the text fits alongside the image");
    assert_eq!(exact.content, "aé");
    assert_eq!(exact.images.len(), 1);
    assert_eq!(strict(2), Err(ParseRichResultError::TextTooLarge));

    let ordinary = parse_rich_result(&frame, OutputLimit { max_bytes: 2 }, false).expect("default truncation");
    assert!(ordinary.content.contains("tool result truncated"));
    assert_eq!(ordinary.images, exact.images);
}

#[test]
fn rich_text_limit_applies_before_sanitization() {
    let limit = OutputLimit::DEFAULT;
    let frame = serde_json::json!({"text": "x".repeat(limit.max_bytes) + "\0", "images": []}).to_string();
    assert_eq!(
        parse_rich_result_with_policy(&frame, limit, false, RichTextOverflow::Reject),
        Err(ParseRichResultError::TextTooLarge)
    );
}

#[test]
fn rich_text_limit_prevents_an_image_notice_from_displacing_text() {
    let limit = OutputLimit::DEFAULT;
    let frame = serde_json::json!({"text": "x".repeat(limit.max_bytes), "images": [{}]}).to_string();
    assert_eq!(
        parse_rich_result_with_policy(&frame, limit, false, RichTextOverflow::Reject),
        Err(ParseRichResultError::TextTooLarge)
    );
}

#[test]
fn unsupported_images_are_omitted_with_a_notice() {
    let frame = r#"{"text":"partial","images":[{"type":"image","data":"!!!","mimeType":"image/png"}]}"#;
    let outcome = parse_rich_result(frame, OutputLimit::DEFAULT, false).expect("valid");
    assert!(outcome.content.starts_with("[Unsupported tool images were omitted.]"));
    assert!(outcome.images.is_empty());
}

#[test]
fn malformed_frames_are_refused() {
    assert_eq!(
        parse_rich_result("not-json", OutputLimit::DEFAULT, false),
        Err(ParseRichResultError::InvalidContent)
    );
    assert_eq!(
        parse_rich_result("[]", OutputLimit::DEFAULT, false),
        Err(ParseRichResultError::InvalidContent)
    );
    assert_eq!(
        parse_rich_result(r#"{"images":[]}"#, OutputLimit::DEFAULT, false),
        Err(ParseRichResultError::MissingText)
    );
    assert_eq!(
        parse_rich_result(r#"{"text":"only text"}"#, OutputLimit::DEFAULT, false),
        Err(ParseRichResultError::MissingImages)
    );
}

#[test]
fn tool_reported_failures_stay_marked_as_errors() {
    let frame = format!(r#"{{"text":"failed","images":[{{"type":"image","data":"{PNG}","mimeType":"image/png"}}]}}"#);
    let outcome = parse_rich_result(&frame, OutputLimit::DEFAULT, true).expect("valid");
    assert!(outcome.is_error);
}
