//! Escaping for text that lands between two quotes in a log line.

use std::fmt::Write as _;

/// The reason a `String` is written into rather than returned from a `Result`.
const WRITE_CANNOT_FAIL: &str = "writing into a String cannot fail";

/// Escaping runs per byte: `\n`, `\r`, `\t`, `\\` and `\"` have short forms, and
/// every byte outside printable ASCII becomes lowercase `\xNN`, so a non-ASCII
/// character escapes as its UTF-8 bytes one at a time. That is what the
/// reference emits, and the escaped text lands in a line a person copies, so its
/// exact shape is observable output.
pub fn write_escaped(out: &mut String, text: &str) {
    for byte in text.bytes() {
        match byte {
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b'\t' => out.push_str("\\t"),
            b'\\' => out.push_str("\\\\"),
            b'"' => out.push_str("\\\""),
            b' '..=b'~' => out.push(char::from(byte)),
            _ => write!(out, "\\x{byte:02x}").expect(WRITE_CANNOT_FAIL),
        }
    }
}

/// Text escaped as the body of a quoted string.
#[must_use]
pub fn escaped(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    write_escaped(&mut out, text);
    out
}

#[cfg(test)]
mod tests {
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
}
