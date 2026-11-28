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
mod tests {
    use super::*;

    #[test]
    fn indentation_is_spaces_and_tabs_and_nothing_else() {
        assert_eq!(left_trim("  \there"), "here");
        assert_eq!(left_trim("here  "), "here  ");
        assert_eq!(left_trim("\n here"), "\n here");
        assert_eq!(left_trim("   "), "");
    }

    #[test]
    fn a_line_of_nothing_but_indentation_is_blank() {
        assert!(is_blank_line(""));
        assert!(is_blank_line(" \t \t"));
        assert!(!is_blank_line(" . "));
        assert!(!is_blank_line("\n"), "a newline is not indentation");
    }

    #[test]
    fn a_word_byte_is_what_emphasis_will_not_open_inside_of() {
        assert!(is_word_byte(b'a'));
        assert!(is_word_byte(b'Z'));
        assert!(is_word_byte(b'7'));
        assert!(is_word_byte(b'_'));
        assert!(!is_word_byte(b'-'));
        assert!(!is_word_byte(b' '));
    }

    #[test]
    fn a_sentence_ending_is_not_part_of_the_url_before_it() {
        for byte in *b".,;:!?" {
            assert!(is_trailing_url_punctuation(byte));
        }
        assert!(!is_trailing_url_punctuation(b'/'));
        assert!(!is_trailing_url_punctuation(b')'));
    }

    #[test]
    fn a_bare_url_may_also_shed_emphasis_markers_at_its_tail() {
        for byte in *b"*_~" {
            assert!(is_trailing_bare_url_byte(byte));
        }
        assert!(!is_trailing_bare_url_byte(b'/'));
    }

    #[test]
    fn inline_spaces_are_only_spaces_and_tabs() {
        assert_eq!(skip_inline_spaces("  \tx", 0), 3);
        assert_eq!(skip_inline_spaces("x", 0), 0);
    }

    #[test]
    fn one_backslash_escapes_and_two_escape_each_other() {
        assert!(is_escaped_punctuation_at(r"\*", 1));
        assert!(
            !is_escaped_punctuation_at(r"\\*", 2),
            "the first backslash escaped the second"
        );
        assert!(is_escaped_punctuation_at(r"\\\*", 3));
    }

    #[test]
    fn nothing_is_escaped_at_the_start_or_past_the_end_or_when_it_is_not_punctuation() {
        assert!(!is_escaped_punctuation_at("*", 0));
        assert!(!is_escaped_punctuation_at(r"\*", 2));
        assert!(!is_escaped_punctuation_at(r"\a", 1));
    }

    #[test]
    fn unescaping_keeps_what_was_escaped_and_drops_the_backslash() {
        assert_eq!(without_punctuation_escapes(r"a \* b"), "a * b");
        assert_eq!(without_punctuation_escapes(r"\\"), r"\");
        assert_eq!(without_punctuation_escapes(r"\_\_bold\_\_"), "__bold__");
    }

    #[test]
    fn text_with_nothing_escaped_in_it_is_handed_back_as_it_stands() {
        let plain = r"a backslash \a and a star *";

        assert!(matches!(without_punctuation_escapes(plain), Cow::Borrowed(_)));
        assert_eq!(without_punctuation_escapes(plain), plain);
    }

    #[test]
    fn unescaping_leaves_text_past_the_ascii_range_intact() {
        assert_eq!(without_punctuation_escapes(r"caf\é"), r"caf\é");
        assert_eq!(without_punctuation_escapes(r"caf\* é"), "caf* é");
    }

    #[test]
    fn a_trailing_backslash_is_a_break_only_when_a_line_follows_it() {
        assert_eq!(without_hard_break_marker(r"line\", LineTermination::Newline), "line");
        assert_eq!(
            without_hard_break_marker(r"line\", LineTermination::EndOfInput),
            r"line\",
            "there is no line to break onto yet"
        );
    }

    #[test]
    fn an_even_run_of_backslashes_is_a_literal_backslash_and_not_a_break() {
        assert_eq!(
            without_hard_break_marker(r"line\\", LineTermination::Newline),
            r"line\\"
        );
        assert_eq!(
            without_hard_break_marker(r"line\\\", LineTermination::Newline),
            r"line\\"
        );
        assert_eq!(without_hard_break_marker("", LineTermination::Newline), "");
    }

    #[test]
    fn emphasis_opens_on_a_run_of_exactly_the_length_asked_about() {
        assert!(is_underscore_open("_a_", 0, UnderscoreRun::Single));
        assert!(!is_underscore_open("__a__", 0, UnderscoreRun::Single));
        assert!(is_underscore_open("__a__", 0, UnderscoreRun::Double));
        assert!(!is_underscore_open("___a___", 0, UnderscoreRun::Double));
    }

    #[test]
    fn emphasis_never_opens_inside_a_word() {
        assert!(!is_underscore_open("snake_case", 5, UnderscoreRun::Single));
        assert!(is_underscore_open("a -_b_", 3, UnderscoreRun::Single));
    }

    #[test]
    fn emphasis_never_opens_onto_a_space_or_off_the_end() {
        assert!(!is_underscore_open("_ a", 0, UnderscoreRun::Single));
        assert!(!is_underscore_open("_", 0, UnderscoreRun::Single));
    }

    #[test]
    fn emphasis_closes_on_a_word_and_not_after_a_space() {
        assert!(is_underscore_close("_a_", 2, UnderscoreRun::Single));
        assert!(!is_underscore_close("_a _", 3, UnderscoreRun::Single));
        assert!(!is_underscore_close("_a_b", 2, UnderscoreRun::Single));
        assert!(!is_underscore_close("_a", 0, UnderscoreRun::Single));
    }

    #[test]
    fn a_closer_is_looked_for_past_the_opener() {
        assert_eq!(
            find_underscore_close("_word_ and more", 1, UnderscoreRun::Single),
            Some(5)
        );
        assert_eq!(find_underscore_close("_never closed", 1, UnderscoreRun::Single), None);
    }

    #[test]
    fn an_underscore_inside_a_code_span_closes_nothing() {
        assert_eq!(
            find_underscore_close("_a `b_c` d_ e", 1, UnderscoreRun::Single),
            Some(10)
        );
    }

    #[test]
    fn a_trailing_newline_ends_the_last_line_rather_than_opening_one() {
        assert_eq!(nth_line("a\nb\n", 0), Some("a"));
        assert_eq!(nth_line("a\nb\n", 1), Some("b"));
        assert_eq!(nth_line("a\nb\n", 2), None);
        assert_eq!(nth_line("a\nb", 1), Some("b"));
        assert_eq!(nth_line("", 0), None);
    }

    #[test]
    fn a_line_is_handed_back_as_it_stands() {
        assert_eq!(nth_line("a\r\nb", 0), Some("a\r"));
        assert_eq!(nth_line("\n\nb", 1), Some(""));
    }

    #[test]
    fn a_run_is_as_long_as_the_marker_it_names() {
        assert_eq!(UnderscoreRun::Single.markers(), 1);
        assert_eq!(UnderscoreRun::Double.markers(), 2);
    }
}
