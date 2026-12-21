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
