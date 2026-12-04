//! Escaping for the model-markup boundary.

use std::borrow::Cow;
use std::fmt;

/// Text that has been encoded for embedding in model markup.
///
/// Its only constructor encodes, so a value of this type cannot be raw and
/// cannot be encoded twice by accident.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelScalar<'a>(Cow<'a, str>);

/// Instruction text that cannot impersonate the markup delimiting its scope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelBody<'a>(Cow<'a, str>);

impl<'a> ModelBody<'a> {
    /// Encodes structure and controls while preserving Markdown whitespace.
    #[must_use]
    pub fn encode(value: &'a str) -> Self {
        Self(encode(value, true))
    }
}

impl fmt::Display for ModelBody<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl<'a> ModelScalar<'a> {
    /// Encodes a value. Borrows when nothing needed escaping.
    #[must_use]
    pub fn encode(value: &'a str) -> Self {
        Self(encode(value, false))
    }

    /// The encoded text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The encoded text, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.0.into_owned()
    }
}

fn encode(value: &str, preserve_layout: bool) -> Cow<'_, str> {
    let should_escape =
        |character| needs_escape(character) && !(preserve_layout && matches!(character, '\n' | '\r' | '\t'));
    if !value.chars().any(should_escape) {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len() + value.len() / 4);
    for character in value.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\u{85}' => out.push_str("&#x85;"),
            '\u{2028}' => out.push_str("&#x2028;"),
            '\u{2029}' => out.push_str("&#x2029;"),
            control if should_escape(control) => {
                out.push_str(&format!("&#x{:02x};", control as u32));
            }
            plain => out.push(plain),
        }
    }
    Cow::Owned(out)
}

impl ModelScalar<'_> {
    /// Encodes a value and JSON-stringifies the encoded form.
    ///
    /// Markup escaping happens first, then the already-safe text is written as a JSON string,
    /// so a skill name carrying quotes cannot reopen JSON structure around the markup.
    #[must_use]
    pub fn encode_json(value: &str) -> String {
        json_string(ModelScalar::encode(value).as_str())
    }
}

impl fmt::Display for ModelScalar<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Reverses [`ModelScalar::encode`] and [`ModelBody::encode`], for a caller
/// reading values back out of markup this module wrote. Text that is not a
/// complete entity passes through unchanged.
#[must_use]
pub fn decode_model_text(value: &str) -> Cow<'_, str> {
    if !value.contains('&') {
        return Cow::Borrowed(value);
    }
    let mut out = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        rest = &rest[start..];
        let decoded = rest.find(';').and_then(|end| {
            let character = match &rest[1..end] {
                "amp" => Some('&'),
                "lt" => Some('<'),
                "gt" => Some('>'),
                "quot" => Some('"'),
                entity => entity
                    .strip_prefix("#x")
                    .and_then(|hex| u32::from_str_radix(hex, 16).ok())
                    .and_then(char::from_u32),
            }?;
            Some((character, end + 1))
        });
        match decoded {
            Some((character, consumed)) => {
                out.push(character);
                rest = &rest[consumed..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

fn needs_escape(character: char) -> bool {
    matches!(character, '&' | '<' | '>' | '"' | '\u{85}' | '\u{2028}' | '\u{2029}') || needs_hex_escape(character)
}

fn needs_hex_escape(character: char) -> bool {
    character <= '\u{1f}' || character == '\u{7f}'
}

/// Quotes `value` as a JSON string without pulling a JSON crate into this leaf.
fn json_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if (control as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", control as u32));
            }
            plain => out.push(plain),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests;
