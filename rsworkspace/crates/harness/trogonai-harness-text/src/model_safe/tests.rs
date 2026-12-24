use super::*;

#[test]
fn nul_bytes_and_invalid_encoding_are_refused() {
    assert!(is_model_safe(b"hello"));
    assert!(!is_model_safe(b"hello\0world"));
    assert!(!is_model_safe(b"\xff"));
}

#[test]
fn safe_text_passes_through() {
    let text = ModelText::sanitized("plain text");
    assert_eq!(text.as_str(), "plain text");
    assert!(!text.was_replaced());
}

#[test]
fn unsafe_bytes_become_a_description_of_themselves() {
    let text = ModelText::from_bytes(b"bad\xff");
    assert_eq!(text.as_str(), "binary or non-utf8 tool output omitted (4 bytes)");
    assert!(text.was_replaced());
}

#[test]
fn a_nul_in_decoded_text_is_still_refused() {
    let text = ModelText::sanitized("bad\0value");
    assert!(text.was_replaced());
    assert!(text.as_str().contains("9 bytes"));
}
