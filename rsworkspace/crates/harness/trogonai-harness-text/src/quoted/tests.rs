use super::*;

#[test]
fn printable_ascii_is_left_alone() {
    assert_eq!(escaped("/home/dev/AGENTS.md"), "/home/dev/AGENTS.md");
}

#[test]
fn a_quote_or_a_newline_cannot_end_the_quoting_early() {
    assert_eq!(escaped("a\"b\nc\td\\e\r"), "a\\\"b\\nc\\td\\\\e\\r");
}

#[test]
fn a_byte_outside_printable_ascii_becomes_its_own_hex_escape() {
    assert_eq!(escaped("caf\u{e9}"), "caf\\xc3\\xa9");
    assert_eq!(escaped("\u{0}\u{1f}\u{7f}"), "\\x00\\x1f\\x7f");
}
