//! Code language profiles and conservative source based language inference.

use std::collections::HashSet;

/// How a profile compares keyword and literal tokens.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeywordCase {
    /// Compare tokens byte for byte.
    Sensitive,
    /// Compare ASCII letters without regard to case.
    AsciiInsensitive,
}

/// Delimiters for a block comment.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BlockComment {
    /// Opening delimiter bytes.
    pub start: &'static [u8],
    /// Closing delimiter bytes.
    pub end: &'static [u8],
}

/// Source shape used to infer a profile when no fence label is present.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Detection {
    /// This profile has no source inference rule.
    None,
    /// A TypeScript assertion with an uppercase type name.
    TypescriptAssertion,
    /// A valid JSON object or array.
    Json,
    /// A bash, zsh, or shell shebang.
    ShellShebang,
    /// A Python function or class header.
    PythonHeader,
    /// A SQL `SELECT` statement containing a `FROM` word.
    SqlSelect,
    /// A Dockerfile beginning with `FROM`.
    DockerfileFrom,
    /// A Go package followed by a function declaration.
    GoPackage,
    /// A Rust function with a body marker or return type.
    RustFunction,
    /// A unified diff or git patch.
    DiffPatch,
}

/// Which numeric tokens take the number color.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NumberColoring {
    /// Every numeric token.
    All,
    /// Only file descriptors glued to a redirect, so bare arguments stay plain.
    RedirectDescriptorsOnly,
    /// None, so prose numbers read as prose.
    Plain,
}

/// How a profile paints its source.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Painting {
    /// Run the token highlighter.
    Tokens,
    /// Paint whole lines by their diff role.
    DiffLines,
}

/// Syntax data used by the code highlighter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Profile {
    /// Canonical profile label.
    pub label: &'static str,
    /// Case insensitive fence aliases.
    pub aliases: &'static [&'static [u8]],
    /// Line comment prefixes.
    pub line_comments: &'static [&'static [u8]],
    /// Optional block comment delimiters.
    pub block_comment: Option<BlockComment>,
    /// Quote bytes recognized by the highlighter.
    pub quotes: &'static [u8],
    /// Keyword tokens.
    pub keywords: &'static [&'static [u8]],
    /// Literal tokens.
    pub literals: &'static [&'static [u8]],
    /// Keyword comparison mode.
    pub keyword_case: KeywordCase,
    /// Optional source inference rule.
    pub detection: Detection,
    /// Whether `$name`, `${name}`, `$(`, and `~` references are colored.
    pub dollar_vars: bool,
    /// Which numeric tokens take the number color.
    pub numbers: NumberColoring,
    /// How the source is painted.
    pub painting: Painting,
}

mod constants;
use constants::PROFILES;

/// Resolves a code fence label using ASCII case insensitive matching.
///
/// The byte input intentionally accepts malformed UTF 8.
#[must_use]
pub fn resolve(label: &[u8]) -> Option<&'static Profile> {
    PROFILES
        .iter()
        .find(|profile| profile.aliases.iter().any(|alias| label.eq_ignore_ascii_case(alias)))
}

/// Infers a profile from a source buffer when a high confidence shape matches.
#[must_use]
pub fn infer(source: &[u8]) -> Option<&'static Profile> {
    PROFILES
        .iter()
        .find(|profile| matches_detection(profile.detection, source))
}

fn matches_detection(detection: Detection, source: &[u8]) -> bool {
    match detection {
        Detection::None => false,
        Detection::TypescriptAssertion => matches_typescript_assertion(source),
        Detection::Json => is_valid_json(source),
        Detection::ShellShebang => matches_shell_shebang(source),
        Detection::PythonHeader => matches_python_header(source),
        Detection::SqlSelect => matches_sql_select(source),
        Detection::DockerfileFrom => starts_with_ignore_case(first_nonblank_line(source), b"from "),
        Detection::GoPackage => {
            starts_with(first_nonblank_line(source), b"package ") && contains_line_start(source, b"func ")
        }
        Detection::RustFunction => matches_rust_function(source),
        Detection::DiffPatch => matches_diff_patch(source),
    }
}

fn matches_diff_patch(source: &[u8]) -> bool {
    let line = first_nonblank_line(source);
    if starts_with(line, b"diff --git ") || starts_with(line, b"@@ ") {
        return true;
    }
    starts_with(line, b"--- ") && source.windows(5).any(|window| window == b"\n+++ ")
}

fn matches_typescript_assertion(source: &[u8]) -> bool {
    let mut start = 0;
    while let Some(relative) = source[start..].windows(5).position(|window| window == b"} as ") {
        let assertion_start = start + relative;
        let type_start = assertion_start + 5;
        if type_start < source.len() && source[type_start].is_ascii_uppercase() {
            return true;
        }
        start = type_start;
    }
    false
}

fn is_valid_json(source: &[u8]) -> bool {
    let trimmed = trim_ascii(source, b" \t\r\n");
    if trimmed.is_empty() || !matches!(trimmed[0], b'{' | b'[') {
        return false;
    }

    let mut index = 0;
    let mut frames = Vec::new();
    if !start_json_value(trimmed, &mut index, &mut frames) {
        return false;
    }

    loop {
        if frames.is_empty() {
            skip_json_whitespace(trimmed, &mut index);
            return index == trimmed.len();
        }

        skip_json_whitespace(trimmed, &mut index);
        let action = match frames.last_mut().expect("nonempty JSON frame stack") {
            JsonFrame::Array(state) => match state {
                ArrayState::ValueOrEnd => {
                    if trimmed.get(index) == Some(&b']') {
                        index += 1;
                        JsonAction::Pop
                    } else {
                        *state = ArrayState::CommaOrEnd;
                        JsonAction::StartValue
                    }
                }
                ArrayState::ValueRequired => {
                    if trimmed.get(index) == Some(&b']') {
                        JsonAction::Invalid
                    } else {
                        *state = ArrayState::CommaOrEnd;
                        JsonAction::StartValue
                    }
                }
                ArrayState::CommaOrEnd => match trimmed.get(index) {
                    Some(b',') => {
                        index += 1;
                        *state = ArrayState::ValueRequired;
                        JsonAction::Continue
                    }
                    Some(b']') => {
                        index += 1;
                        JsonAction::Pop
                    }
                    _ => JsonAction::Invalid,
                },
            },
            JsonFrame::Object { state, .. } => match state {
                ObjectState::KeyOrEnd => match trimmed.get(index) {
                    Some(b'}') => {
                        index += 1;
                        JsonAction::Pop
                    }
                    Some(b'"') => JsonAction::ObjectKey,
                    _ => JsonAction::Invalid,
                },
                ObjectState::KeyRequired => match trimmed.get(index) {
                    Some(b'"') => JsonAction::ObjectKey,
                    _ => JsonAction::Invalid,
                },
                ObjectState::Colon => {
                    if trimmed.get(index) == Some(&b':') {
                        index += 1;
                        *state = ObjectState::Value;
                        JsonAction::Continue
                    } else {
                        JsonAction::Invalid
                    }
                }
                ObjectState::Value => {
                    *state = ObjectState::CommaOrEnd;
                    JsonAction::StartValue
                }
                ObjectState::CommaOrEnd => match trimmed.get(index) {
                    Some(b',') => {
                        index += 1;
                        *state = ObjectState::KeyRequired;
                        JsonAction::Continue
                    }
                    Some(b'}') => {
                        index += 1;
                        JsonAction::Pop
                    }
                    _ => JsonAction::Invalid,
                },
            },
        };

        match action {
            JsonAction::Continue => skip_json_whitespace(trimmed, &mut index),
            JsonAction::Pop => {
                frames.pop();
                skip_json_whitespace(trimmed, &mut index);
            }
            JsonAction::StartValue => {
                if !start_json_value(trimmed, &mut index, &mut frames) {
                    return false;
                }
            }
            JsonAction::ObjectKey => {
                let Some((next_index, key)) = parse_json_string(trimmed, index) else {
                    return false;
                };
                index = next_index;
                let Some(JsonFrame::Object { state, keys }) = frames.last_mut() else {
                    return false;
                };
                if !keys.insert(key) {
                    return false;
                }
                *state = ObjectState::Colon;
                skip_json_whitespace(trimmed, &mut index);
            }
            JsonAction::Invalid => return false,
        }
    }
}

enum JsonAction {
    Continue,
    StartValue,
    ObjectKey,
    Pop,
    Invalid,
}

enum JsonFrame {
    Array(ArrayState),
    Object { state: ObjectState, keys: HashSet<String> },
}

enum ArrayState {
    ValueOrEnd,
    ValueRequired,
    CommaOrEnd,
}

enum ObjectState {
    KeyOrEnd,
    KeyRequired,
    Colon,
    Value,
    CommaOrEnd,
}

fn start_json_value(source: &[u8], index: &mut usize, frames: &mut Vec<JsonFrame>) -> bool {
    skip_json_whitespace(source, index);
    match source.get(*index) {
        Some(b'{') => {
            *index += 1;
            frames.push(JsonFrame::Object {
                state: ObjectState::KeyOrEnd,
                keys: HashSet::new(),
            });
            true
        }
        Some(b'[') => {
            *index += 1;
            frames.push(JsonFrame::Array(ArrayState::ValueOrEnd));
            true
        }
        Some(b'"') => parse_json_string(source, *index)
            .map(|(next_index, _)| *index = next_index)
            .is_some(),
        Some(b't') => consume_json_literal(source, index, b"true"),
        Some(b'f') => consume_json_literal(source, index, b"false"),
        Some(b'n') => consume_json_literal(source, index, b"null"),
        Some(b'-' | b'0'..=b'9') => parse_json_number(source, *index)
            .map(|next_index| *index = next_index)
            .is_some(),
        _ => false,
    }
}

fn parse_json_string(source: &[u8], index: usize) -> Option<(usize, String)> {
    if source.get(index) != Some(&b'"') {
        return None;
    }
    let mut cursor = index + 1;
    let mut escaped = false;
    while cursor < source.len() {
        let byte = source[cursor];
        if byte == b'"' && !escaped {
            let next_index = cursor + 1;
            let value = serde_json::from_slice::<String>(&source[index..next_index]).ok()?;
            return Some((next_index, value));
        }
        if byte == b'\\' {
            escaped = !escaped;
        } else {
            escaped = false;
        }
        cursor += 1;
    }
    None
}

fn parse_json_number(source: &[u8], index: usize) -> Option<usize> {
    let mut cursor = index;
    if source.get(cursor) == Some(&b'-') {
        cursor += 1;
    }
    match source.get(cursor) {
        Some(b'0') => cursor += 1,
        Some(b'1'..=b'9') => {
            cursor += 1;
            while source.get(cursor).is_some_and(u8::is_ascii_digit) {
                cursor += 1;
            }
        }
        _ => return None,
    }
    if source.get(cursor) == Some(&b'.') {
        cursor += 1;
        let fraction_start = cursor;
        while source.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        if cursor == fraction_start {
            return None;
        }
    }
    if matches!(source.get(cursor), Some(b'e' | b'E')) {
        cursor += 1;
        if matches!(source.get(cursor), Some(b'+' | b'-')) {
            cursor += 1;
        }
        let exponent_start = cursor;
        while source.get(cursor).is_some_and(u8::is_ascii_digit) {
            cursor += 1;
        }
        if cursor == exponent_start {
            return None;
        }
    }
    Some(cursor)
}

fn consume_json_literal(source: &[u8], index: &mut usize, literal: &[u8]) -> bool {
    if source.get(*index..).is_some_and(|tail| tail.starts_with(literal)) {
        *index += literal.len();
        true
    } else {
        false
    }
}

fn skip_json_whitespace(source: &[u8], index: &mut usize) {
    while source
        .get(*index)
        .is_some_and(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
    {
        *index += 1;
    }
}

fn matches_shell_shebang(source: &[u8]) -> bool {
    let line = first_nonblank_line(source);
    line.starts_with(b"#!")
        && (line.windows(4).any(|window| window == b"bash")
            || line.windows(3).any(|window| window == b"zsh")
            || line.windows(3).any(|window| window == b"/sh"))
}

fn matches_python_header(source: &[u8]) -> bool {
    let line = first_nonblank_line(source);
    (line.starts_with(b"def ") || line.starts_with(b"class ")) && line.ends_with(b":")
}

fn matches_sql_select(source: &[u8]) -> bool {
    starts_with_ignore_case(first_nonblank_line(source), b"select ") && contains_word_ignore_case(source, b"from")
}

fn matches_rust_function(source: &[u8]) -> bool {
    let line = first_nonblank_line(source);
    if !line.starts_with(b"fn ") && !line.starts_with(b"pub fn ") {
        return false;
    }
    source.windows(4).any(|window| window == b"let ")
        || source.windows(8).any(|window| window == b"println!")
        || line.windows(2).any(|window| window == b"->")
}

fn first_nonblank_line(source: &[u8]) -> &[u8] {
    source
        .split(|byte| *byte == b'\n')
        .map(|line| trim_ascii(line, b" \t\r"))
        .find(|line| !line.is_empty())
        .unwrap_or_default()
}

fn contains_line_start(source: &[u8], prefix: &[u8]) -> bool {
    source.starts_with(prefix)
        || source
            .split(|byte| *byte == b'\n')
            .skip(1)
            .any(|line| line.starts_with(prefix))
}

fn starts_with(text: &[u8], prefix: &[u8]) -> bool {
    text.starts_with(prefix)
}

fn starts_with_ignore_case(text: &[u8], prefix: &[u8]) -> bool {
    text.get(..prefix.len())
        .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
}

fn contains_word_ignore_case(source: &[u8], word: &[u8]) -> bool {
    if word.len() > source.len() {
        return false;
    }
    (0..=source.len() - word.len()).any(|index| {
        let end = index + word.len();
        source[index..end].eq_ignore_ascii_case(word)
            && (index == 0 || !is_word_byte(source[index - 1]))
            && (end == source.len() || !is_word_byte(source[end]))
    })
}

fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn trim_ascii<'a>(source: &'a [u8], bytes: &[u8]) -> &'a [u8] {
    let start = source
        .iter()
        .position(|byte| !bytes.contains(byte))
        .unwrap_or(source.len());
    let end = source
        .iter()
        .rposition(|byte| !bytes.contains(byte))
        .map_or(start, |index| index + 1);
    &source[start..end]
}

#[cfg(test)]
mod tests;
