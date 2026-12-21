use super::*;

#[test]
fn flanking_classes_follow_unicode_general_categories() {
    assert!(is_punctuation_or_symbol(0x2014));
    assert!(is_punctuation_or_symbol(0x201C));
    assert!(is_punctuation_or_symbol(0x00D7));
    assert!(is_punctuation_or_symbol(0xFF0C));
    assert!(is_punctuation_or_symbol(0x1F600));
    assert!(is_punctuation_or_symbol(0x1F979));
    assert!(!is_punctuation_or_symbol(0x00B5));
    assert!(!is_punctuation_or_symbol(0x00AA));
    assert!(!is_punctuation_or_symbol(0x3031));
    assert!(!is_punctuation_or_symbol(0x4E2D));
    assert!(!is_punctuation_or_symbol(0x2460));
    assert!(is_punctuation_or_symbol(b'*' as u32) && !is_punctuation_or_symbol(b'a' as u32));
    assert!(is_whitespace(0x00A0) && is_whitespace(0x3000) && is_whitespace(0x2003));
    assert!(is_whitespace(b' ' as u32) && is_whitespace(b'\t' as u32));
    assert!(!is_whitespace(0x200B));
}
