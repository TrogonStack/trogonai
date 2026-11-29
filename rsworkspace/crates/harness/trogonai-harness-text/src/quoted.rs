//! Escaping for text that lands between two quotes in a log line.

use std::fmt::Write as _;

mod constants;
use constants::WRITE_CANNOT_FAIL;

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
mod tests;
