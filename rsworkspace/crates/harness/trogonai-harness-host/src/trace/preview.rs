//! Shortening text and JSON so a trace line can hold it.

use std::fmt::Write as _;

use serde_json::Value;

mod constants;
pub use constants::TERMINAL_PREVIEW_SOURCE_BYTES;
use constants::{ESCAPE, MAX_DEPTH, MAX_LISTED_FIELDS};

/// The first line of `text`, trimmed, held to `max_bytes`.
///
/// A preview exists to be written into a line someone reads, and half a character is not text.
/// The clamp here stops at the last character that fits whole.
#[must_use]
pub fn preview(text: &str, max_bytes: usize) -> &str {
    let trimmed = trim_ascii(text);
    let line_end = trimmed.find('\n').unwrap_or(trimmed.len());
    let first_line = trimmed[..line_end].trim_end_matches('\r');
    clamp_to_character(first_line, max_bytes)
}

/// The first line of `text` with terminal control sequences removed.
///
/// Colour and hyperlink escapes are dropped outright, tabs and line breaks
/// become spaces, and any other control character becomes `?`, so a trace line
/// cannot reposition the cursor of whatever is displaying it.
#[must_use]
pub fn terminal_preview(text: &str, max_bytes: usize) -> String {
    let source = preview(text, TERMINAL_PREVIEW_SOURCE_BYTES);
    let bytes = source.as_bytes();
    let mut sanitized = String::new();
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == ESCAPE {
            index = next_character_boundary(source, skip_terminal_escape(bytes, index));
            continue;
        }
        #[expect(
            clippy::expect_used,
            reason = "index only ever lands on a character boundary inside the source"
        )]
        let character = source[index..]
            .chars()
            .next()
            .expect("index is a character boundary inside the source");
        let kept = sanitize(character);
        if sanitized.len() + kept.len_utf8() > max_bytes {
            break;
        }
        sanitized.push(kept);
        index += character.len_utf8();
    }
    sanitized
}

/// The shape of a JSON body, with every value replaced by a description of it.
#[must_use]
pub fn redacted_json_preview(text: &str) -> String {
    json_preview(text, KeyPolicy::Preserve)
}

/// The shape of a JSON body, with the field names dropped as well.
///
/// For bodies where a name is as revealing as a value, such as an environment
/// block or a dynamically registered tool's arguments.
#[must_use]
pub fn keyless_json_preview(text: &str) -> String {
    json_preview(text, KeyPolicy::Omit)
}

/// [`keyless_json_preview`] for a value that is already parsed.
#[must_use]
pub fn keyless_value_preview(value: &Value) -> String {
    let mut out = String::new();
    write_value(&mut out, value, 0, KeyPolicy::Omit);
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyPolicy {
    Preserve,
    Omit,
}

fn json_preview(text: &str, key_policy: KeyPolicy) -> String {
    if text.is_empty() {
        return "<empty>".to_owned();
    }
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        return format!("<invalid-json bytes={}>", text.len());
    };
    let mut out = String::new();
    write_value(&mut out, &value, 0, key_policy);
    out
}

/// Writes one value's shape.
///
/// Field order follows [`serde_json`], which orders a map by key rather than by position in the
/// document.
fn write_value(out: &mut String, value: &Value, depth: usize, key_policy: KeyPolicy) {
    match value {
        Value::Object(fields) => {
            if depth >= MAX_DEPTH {
                let _ = write!(out, "<object_fields={}>", fields.len());
                return;
            }
            match key_policy {
                KeyPolicy::Preserve => {
                    out.push('{');
                    for (written, (name, field)) in fields.iter().enumerate() {
                        if written > 0 {
                            out.push(',');
                        }
                        if written >= MAX_LISTED_FIELDS {
                            out.push_str("...");
                            break;
                        }
                        let _ = write!(out, "{}", Value::from(name.as_str()));
                        out.push(':');
                        write_value(out, field, depth + 1, key_policy);
                    }
                    out.push('}');
                }
                KeyPolicy::Omit => {
                    let _ = write!(out, "<object_fields={}", fields.len());
                    if !fields.is_empty() {
                        out.push_str(" values=[");
                        for (written, field) in fields.values().enumerate() {
                            if written > 0 {
                                out.push(',');
                            }
                            if written >= MAX_LISTED_FIELDS {
                                out.push_str("...");
                                break;
                            }
                            write_value(out, field, depth + 1, key_policy);
                        }
                        out.push(']');
                    }
                    out.push('>');
                }
            }
        }
        Value::Array(items) => {
            let _ = write!(out, "<array_len={}>", items.len());
        }
        Value::String(text) => {
            let _ = write!(out, "<string_bytes={}>", text.len());
        }
        Value::Number(_) => out.push_str("<number>"),
        Value::Bool(_) => out.push_str("<bool>"),
        Value::Null => out.push_str("<null>"),
    }
}

/// `std.mem.trim(u8, text, " \t\r\n")` is an ASCII byte set, where [`str::trim`]
/// is Unicode-aware and would also take a vertical tab or a non-breaking space.
fn trim_ascii(text: &str) -> &str {
    text.trim_matches(|character| matches!(character, ' ' | '\t' | '\r' | '\n'))
}

fn clamp_to_character(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn next_character_boundary(text: &str, mut index: usize) -> usize {
    while index < text.len() && !text.is_char_boundary(index) {
        index += 1;
    }
    index.min(text.len())
}

fn sanitize(character: char) -> char {
    if matches!(character, '\r' | '\n' | '\t') {
        ' '
    } else if (character as u32) < 0x20 || character == '\u{7f}' {
        '?'
    } else {
        character
    }
}

/// The index just past the escape sequence starting at `start`.
///
/// A CSI sequence ends at its first byte in `0x40..=0x7e`, an OSC sequence at a
/// bell or a string terminator, and anything else is two bytes long. An
/// unterminated sequence consumes the rest of the text, which is what keeps a
/// truncated escape from being displayed.
fn skip_terminal_escape(bytes: &[u8], start: usize) -> usize {
    if start + 1 >= bytes.len() {
        return start + 1;
    }
    match bytes[start + 1] {
        b'[' => bytes
            .iter()
            .enumerate()
            .skip(start + 2)
            .find(|(_, byte)| (0x40..=0x7e).contains(*byte))
            .map_or(bytes.len(), |(index, _)| index + 1),
        b']' => {
            let mut index = start + 2;
            while index < bytes.len() {
                if bytes[index] == 0x07 {
                    return index + 1;
                }
                if bytes[index] == ESCAPE && bytes.get(index + 1) == Some(&b'\\') {
                    return index + 2;
                }
                index += 1;
            }
            bytes.len()
        }
        _ => start + 2,
    }
}

#[cfg(test)]
mod tests;
