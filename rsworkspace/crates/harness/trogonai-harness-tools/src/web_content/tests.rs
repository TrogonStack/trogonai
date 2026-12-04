use super::{Kind, classify};

#[test]
fn a_declared_media_type_is_read_without_its_parameters_or_its_case() {
    for (declared, kind, mime_type) in [
        ("Text/HTML; Charset=UTF-8", Kind::Html, "text/html"),
        ("TEXT/PLAIN", Kind::Text, "text/plain"),
        ("application/json; charset=utf-8", Kind::Text, "application/json"),
        ("application/activity+json", Kind::Text, "application/activity+json"),
        ("application/xml", Kind::Text, "application/xml"),
        ("application/rss+xml", Kind::Text, "application/rss+xml"),
        ("application/javascript", Kind::Text, "application/javascript"),
        ("application/x-javascript", Kind::Text, "application/x-javascript"),
        ("application/xhtml+xml", Kind::Html, "application/xhtml+xml"),
        ("application/pdf", Kind::Binary, "application/pdf"),
        ("  text/plain  ", Kind::Text, "text/plain"),
    ] {
        let classification = classify(Some(declared), b"hello");

        assert_eq!(classification.kind(), kind, "{declared}");
        assert_eq!(classification.mime_type(), mime_type, "{declared}");
        assert!(classification.is_declared(), "{declared}");
    }
}

#[test]
fn a_header_that_states_nothing_still_states_it() {
    let classification = classify(Some("; charset=utf-8"), b"hello");

    assert_eq!(classification.kind(), Kind::Binary);
    assert_eq!(classification.mime_type(), "application/octet-stream");
    assert!(classification.is_declared());
}

#[test]
fn a_response_with_no_media_type_is_classified_by_its_bytes() {
    let text = classify(None, b"hello");

    assert_eq!(text.kind(), Kind::Text);
    assert_eq!(text.mime_type(), "text/plain");
    assert!(!text.is_declared());

    let binary = classify(None, b"bad\0text");

    assert_eq!(binary.kind(), Kind::Binary);
    assert_eq!(binary.mime_type(), "application/octet-stream");
    assert!(!binary.is_declared());
}

#[test]
fn a_media_type_the_body_disagrees_with_is_believed_anyway() {
    let classification = classify(Some("text/html"), b"bad\0text");

    assert_eq!(classification.kind(), Kind::Html);
    assert!(classification.is_declared());
}
