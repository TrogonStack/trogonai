//! Renderer output remains safe and complete at the durable cached-view boundary.
#![allow(clippy::expect_used, clippy::unwrap_used)]

use trogonai_harness_session::resume_view::{MAX_TEXT_BYTES, RenderedText, ResumeViewError};

#[test]
fn rendered_capture_keeps_image_labels_and_styling_without_live_hyperlinks() {
    let source = "\x1b[1m\x1b]8;;file:///workspace/image.png\x1b\\[Image 1]\x1b]8;;\x1b\\\x1b[0m\nanswer";
    let captured = RenderedText::capture(source).expect("rendered image capture");
    assert!(captured.complete());
    assert_eq!(captured.into_text(), "\x1b[1m[Image 1]\x1b[0m\nanswer");
}

#[test]
fn rendered_capture_rejects_terminal_mutation_and_unterminated_links() {
    for source in ["answer\x1b[2J", "answer\x1b]52;;clipboard\x07", "answer\x1b]8;;url"] {
        assert_eq!(RenderedText::capture(source), Err(ResumeViewError::Invalid));
    }
}

#[test]
fn rendered_capture_bounds_whole_unicode_scalars_and_styling_sequences() {
    let prefix = "x".repeat(MAX_TEXT_BYTES - 1);
    for tail in ["é", "\x1b[1my"] {
        let captured = RenderedText::capture(&format!("{prefix}{tail}")).unwrap();
        assert!(!captured.complete());
        assert_eq!(captured.into_text(), prefix);
    }
    let captured = RenderedText::capture(&"x".repeat(MAX_TEXT_BYTES)).unwrap();
    assert!(captured.complete());
    assert_eq!(captured.into_text().len(), MAX_TEXT_BYTES);
}
