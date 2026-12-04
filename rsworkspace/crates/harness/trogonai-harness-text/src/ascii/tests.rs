use super::*;

#[test]
fn an_empty_needle_matches_and_an_oversized_one_does_not() {
    assert!(contains_ignore_case("Haystack", ""));
    assert!(!contains_ignore_case("short", "longer needle"));
    assert!(contains_ignore_case("Local Coding Assistant", "coding"));
}

#[test]
fn vertical_tab_ends_a_word() {
    assert!(is_whitespace(0x0b), "Zig counts it, so this must too");
    assert!(!0x0b_u8.is_ascii_whitespace(), "and Rust does not");
}
