//! Match the original recorder's Python sorted JSON representation for
//! tool argument strings and full-body budget digests. Captures stay intact.
use serde_json::Value;
use std::fmt::Write;

pub(super) fn encode(value: &mut Value, spaced: bool) -> String {
    value.sort_all_objects();
    let compact = value.to_string();
    let mut out = String::with_capacity(compact.len());
    let mut quoted = false;
    let mut escaped = false;
    for c in compact.chars() {
        if c >= '\u{7f}' {
            for unit in c.encode_utf16(&mut [0; 2]) {
                let _ = write!(out, "\\u{unit:04x}");
            }
            continue;
        }
        out.push(c);
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = true;
        } else if c == '"' {
            quoted = !quoted;
        } else if spaced && !quoted && matches!(c, ':' | ',') {
            out.push(' ');
        }
    }
    out
}

#[test]
fn sorting_preserves_literal_punctuation_and_ascii_escapes() {
    let mut data = serde_json::json!({"z": [1,"a,b:c", "👀"], "a":"é"});
    assert_eq!(
        encode(&mut data, true),
        r#"{"a": "\u00e9", "z": [1, "a,b:c", "\ud83d\udc40"]}"#
    );
    assert_eq!(
        encode(&mut data, false),
        r#"{"a":"\u00e9","z":[1,"a,b:c","\ud83d\udc40"]}"#
    );
}
