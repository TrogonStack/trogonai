//! Shortening text and JSON so a trace line can hold it.

use std::fmt::Write as _;

use serde_json::Value;

/// How much of the source [`terminal_preview`] reads before sanitizing it.
pub const TERMINAL_PREVIEW_SOURCE_BYTES: usize = 512;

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

const ESCAPE: u8 = 0x1b;

/// The most fields a preview names before it says `...` instead.
const MAX_LISTED_FIELDS: usize = 6;

/// How deep a preview descends before reporting a field count instead.
const MAX_DEPTH: usize = 2;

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
                        let quoted = serde_json::to_string(name).expect("a string always serializes as JSON");
                        out.push_str(&quoted);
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
mod tests {
    use super::*;

    #[test]
    fn a_preview_is_the_first_line_with_the_surrounding_blanks_gone() {
        assert_eq!(preview(" \t\nfirst\nsecond\n ", 128), "first");
        assert_eq!(preview("first\r\nsecond", 128), "first");
        assert_eq!(preview("  borrowed  ", 128), "borrowed");
    }

    #[test]
    fn a_preview_clamps_by_bytes_but_never_inside_a_character() {
        assert_eq!(preview("abcdef", 4), "abcd");
        assert_eq!(
            preview("aé", 2),
            "a",
            "the ceiling lands inside the two bytes of é, so é does not appear at all"
        );
        assert_eq!(preview("aé", 3), "aé");
    }

    #[test]
    fn a_terminal_preview_keeps_the_text_and_drops_the_control_of_it() {
        assert_eq!(
            terminal_preview(
                "hi \x1b[31mred\x1b[0m \x1b]8;;https://example.com\x07link\x1b]8;;\x07\nnext",
                64,
            ),
            "hi red link",
        );
    }

    #[test]
    fn a_control_character_a_terminal_would_act_on_cannot_survive_a_preview() {
        assert_eq!(terminal_preview("a\tb\u{7f}c\u{1}d", 64), "a b?c?d");
        assert_eq!(
            terminal_preview("bell\x07here", 64),
            "bell?here",
            "a bare bell is not an escape sequence and is reported rather than dropped"
        );
    }

    #[test]
    fn an_unterminated_escape_takes_the_rest_of_the_line_with_it() {
        assert_eq!(terminal_preview("before\x1b[31", 64), "before");
        assert_eq!(terminal_preview("before\x1b", 64), "before");
    }

    #[test]
    fn a_json_preview_reports_the_shape_and_none_of_the_values() {
        let redacted =
            redacted_json_preview(r#"{"path":"secret.txt","content":"very secret","nested":{"token":"abc"}}"#);
        assert!(redacted.contains(r#""path":<string_bytes=10>"#), "{redacted}");
        assert!(redacted.contains(r#""content":<string_bytes=11>"#), "{redacted}");
        for secret in ["secret.txt", "very secret", "abc"] {
            assert!(!redacted.contains(secret), "{redacted} leaked {secret}");
        }
    }

    #[test]
    fn a_keyless_json_preview_reports_neither_the_names_nor_the_values() {
        let keyless = keyless_json_preview(
            r#"{"TROGONAI_DYNAMIC_PATH":"secret.txt","TROGONAI_DYNAMIC_CONTENT":"very secret","nested":{"TROGONAI_DYNAMIC_TOKEN":"abc"}}"#,
        );
        assert!(keyless.contains("<object_fields=3 values=["), "{keyless}");
        for secret in [
            "TROGONAI_DYNAMIC_PATH",
            "TROGONAI_DYNAMIC_CONTENT",
            "TROGONAI_DYNAMIC_TOKEN",
            "secret.txt",
            "very secret",
            "abc",
        ] {
            assert!(!keyless.contains(secret), "{keyless} leaked {secret}");
        }
    }

    #[test]
    fn an_empty_body_and_an_unparseable_one_are_told_apart() {
        assert_eq!(redacted_json_preview(""), "<empty>");
        assert_eq!(keyless_json_preview(""), "<empty>");
        assert_eq!(redacted_json_preview("{not json"), "<invalid-json bytes=9>");
    }

    #[test]
    fn a_preview_stops_naming_fields_after_six_of_them() {
        let body = r#"{"a":1,"b":1,"c":1,"d":1,"e":1,"f":1,"g":1,"h":1}"#;
        assert_eq!(
            redacted_json_preview(body),
            r#"{"a":<number>,"b":<number>,"c":<number>,"d":<number>,"e":<number>,"f":<number>,...}"#,
        );
        assert_eq!(
            keyless_json_preview(body),
            "<object_fields=8 values=[<number>,<number>,<number>,<number>,<number>,<number>,...]>",
        );
    }

    #[test]
    fn a_deep_object_is_counted_rather_than_descended_into() {
        assert_eq!(
            redacted_json_preview(r#"{"a":{"b":{"c":1,"d":2}}}"#),
            r#"{"a":{"b":<object_fields=2>}}"#,
        );
    }

    #[test]
    fn every_kind_of_value_has_a_shape_of_its_own() {
        assert_eq!(
            redacted_json_preview(r#"{"s":"xy","n":1.5,"b":true,"z":null,"a":[1,2,3],"o":{}}"#),
            r#"{"s":<string_bytes=2>,"n":<number>,"b":<bool>,"z":<null>,"a":<array_len=3>,"o":{}}"#,
        );
    }

    #[test]
    fn an_empty_object_names_no_values_at_all() {
        assert_eq!(keyless_json_preview("{}"), "<object_fields=0>");
    }

    #[test]
    fn a_parsed_value_previews_the_same_way_an_unparsed_body_does() {
        let body = r#"{"k":"secret"}"#;
        let value: Value = serde_json::from_str(body).expect("valid JSON");
        assert_eq!(keyless_value_preview(&value), keyless_json_preview(body));
    }
}
