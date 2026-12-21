//! Scanning the markdown an assistant writes.
//!
//! The rules are CommonMark's, and they are kept byte for byte with the
//! reference: a renderer that disagreed by one byte would open emphasis the
//! model never opened.

use std::borrow::Cow;

/// How long a run of underscores is.
///
/// Only those two lengths mean anything: one underscore opens emphasis and two open strong
/// emphasis, and three or more is a run CommonMark reads as something else entirely. Naming the
/// two lengths leaves nothing to refuse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnderscoreRun {
    /// `_`, which opens emphasis.
    Single,
    /// `__`, which opens strong emphasis.
    Double,
}

impl UnderscoreRun {
    /// How many underscores the run is.
    #[must_use]
    pub const fn markers(self) -> usize {
        match self {
            Self::Single => 1,
            Self::Double => 2,
        }
    }
}

/// Whether a line was followed by a newline or ended the text.
///
/// A backslash at the end of a line is a hard break only when there is a line
/// after it to break onto. Mid-stream the last line of a chunk has no newline
/// yet, and reading its trailing backslash as a break would show a break the
/// model has not written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineTermination {
    /// A newline followed the line.
    Newline,
    /// The line ran to the end of what has arrived.
    EndOfInput,
}

/// Whether a byte is one of the two markdown counts as indentation.
///
/// Not the same question as whitespace: a newline never indents anything, and
/// treating one as indentation would join two lines.
#[must_use]
pub const fn is_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t')
}

/// Whether a byte can be part of a word, for the purpose of emphasis.
#[must_use]
pub const fn is_word_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

/// Whether a byte ends a sentence rather than the URL before it.
///
/// An autolinked URL at the end of a sentence swallows the full stop unless
/// something says the full stop was never part of it.
#[must_use]
pub const fn is_trailing_url_punctuation(byte: u8) -> bool {
    matches!(byte, b'.' | b',' | b';' | b':' | b'!' | b'?')
}

/// Whether a byte may be stripped from the end of a bare URL.
///
/// Sentence punctuation and emphasis markers that followed the URL into the
/// scan are not part of the destination.
#[must_use]
pub const fn is_trailing_bare_url_byte(byte: u8) -> bool {
    is_trailing_url_punctuation(byte) || matches!(byte, b'*' | b'_' | b'~')
}

/// Skips the inline spaces that may sit between a link destination and its title.
#[must_use]
pub const fn skip_inline_spaces(text: &str, start: usize) -> usize {
    let bytes = text.as_bytes();
    let mut index = start;
    while index < bytes.len() && is_space(bytes[index]) {
        index += 1;
    }
    index
}

/// The line without the indentation in front of it.
#[must_use]
pub fn left_trim(line: &str) -> &str {
    let end = line
        .as_bytes()
        .iter()
        .position(|byte| !is_space(*byte))
        .unwrap_or(line.len());
    &line[end..]
}

/// Whether a line holds nothing but indentation.
#[must_use]
pub fn is_blank_line(line: &str) -> bool {
    line.bytes().all(is_space)
}

/// Whether the byte at `index` is punctuation an odd run of backslashes escaped.
///
/// Odd, because backslashes escape each other first: in `\\*` the first
/// backslash escapes the second, and the asterisk is left standing on its own.
#[must_use]
pub fn is_escaped_punctuation_at(text: &str, index: usize) -> bool {
    let bytes = text.as_bytes();
    if index == 0 || index >= bytes.len() || !bytes[index].is_ascii_punctuation() {
        return false;
    }
    let slashes = bytes[..index].iter().rev().take_while(|byte| **byte == b'\\').count();
    slashes % 2 == 1
}

/// The text with every escaping backslash dropped and what it escaped kept.
///
/// Borrowing back the text when nothing was escaped says the same thing without copying a
/// paragraph that had no escapes in it, which is nearly all of them.
#[must_use]
pub fn without_punctuation_escapes(text: &str) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    if !bytes
        .iter()
        .enumerate()
        .any(|(index, byte)| *byte == b'\\' && is_escaped_punctuation_at(text, index + 1))
    {
        return Cow::Borrowed(text);
    }

    let mut out = String::with_capacity(text.len());
    let mut walk = text.char_indices();
    while let Some((index, character)) = walk.next() {
        if character == '\\' && is_escaped_punctuation_at(text, index + 1) {
            out.push(char::from(bytes[index + 1]));
            walk.next();
            continue;
        }
        out.push(character);
    }
    Cow::Owned(out)
}

/// The line without the backslash that made it a hard break.
///
/// Only an odd run of backslashes is a break: an even one is backslashes
/// escaping each other, and the line ends in a literal backslash.
#[must_use]
pub fn without_hard_break_marker(line: &str, termination: LineTermination) -> &str {
    if termination == LineTermination::EndOfInput || !line.ends_with('\\') {
        return line;
    }
    let slashes = line.as_bytes().iter().rev().take_while(|byte| **byte == b'\\').count();
    if slashes % 2 == 0 {
        return line;
    }
    &line[..line.len() - 1]
}

/// Whether the run of underscores at `index` is exactly this long.
///
/// Exactly, because a longer run is not a marker of this length that happens to
/// have more underscores beside it. `___` opens neither emphasis nor strong
/// emphasis by this rule.
fn is_exact_underscore_run(text: &str, index: usize, run: UnderscoreRun) -> bool {
    let bytes = text.as_bytes();
    let end = index + run.markers();
    if end > bytes.len() {
        return false;
    }
    if index > 0 && bytes[index - 1] == b'_' {
        return false;
    }
    if end < bytes.len() && bytes[end] == b'_' {
        return false;
    }
    bytes[index..end].iter().all(|byte| *byte == b'_')
}

/// Whether the run of underscores at `index` opens emphasis.
///
/// Underscores inside a word never open emphasis, which is what keeps
/// `snake_case_names` from turning half a name italic.
#[must_use]
pub fn is_underscore_open(text: &str, index: usize, run: UnderscoreRun) -> bool {
    if !is_exact_underscore_run(text, index, run) {
        return false;
    }
    let bytes = text.as_bytes();
    let after = index + run.markers();
    if after >= bytes.len() || is_space(bytes[after]) {
        return false;
    }
    index == 0 || !is_word_byte(bytes[index - 1])
}

/// Whether the run of underscores at `index` closes emphasis.
#[must_use]
pub fn is_underscore_close(text: &str, index: usize, run: UnderscoreRun) -> bool {
    if !is_exact_underscore_run(text, index, run) {
        return false;
    }
    let bytes = text.as_bytes();
    if index == 0 || is_space(bytes[index - 1]) {
        return false;
    }
    let after = index + run.markers();
    after >= bytes.len() || !is_word_byte(bytes[after])
}

/// Where the emphasis opened at `start` closes, if it closes at all.
///
/// Backticks are counted along the way, because an underscore inside a code
/// span is a literal underscore and closes nothing.
#[must_use]
pub fn find_underscore_close(text: &str, start: usize, run: UnderscoreRun) -> Option<usize> {
    let bytes = text.as_bytes();
    let mut in_code = false;
    for (index, byte) in bytes.iter().enumerate().skip(start) {
        if *byte == b'`' {
            in_code = !in_code;
            continue;
        }
        if !in_code && is_underscore_close(text, index, run) {
            return Some(index);
        }
    }
    None
}

/// The newline-separated lines of the text.
///
/// A trailing newline ends the last line rather than opening an empty one, so
/// text and the same text with a newline on the end have the same lines, and
/// text with nothing in it has no lines at all. Each line comes back as it
/// stands, carriage return included, because whether that matters is the
/// caller's question.
pub fn lines(text: &str) -> impl Iterator<Item = &str> {
    let body = text.strip_suffix('\n').unwrap_or(text);
    let count = if text.is_empty() { 0 } else { usize::MAX };
    body.split('\n').take(count)
}

/// The `n`th line of the text, counting from zero.
#[must_use]
pub fn nth_line(text: &str, n: usize) -> Option<&str> {
    lines(text).nth(n)
}

#[cfg(test)]
mod tests;
