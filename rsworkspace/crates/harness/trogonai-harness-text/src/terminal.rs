//! Text on its way to a terminal.
//!
//! Bytes that reach a terminal unescaped are instructions to it: a filename
//! holding `\x1b[2J` clears the screen of whoever lists the directory, and one
//! holding `\u{202e}` reverses the reading order so a name ending in `gpj.exe`
//! renders as if it ended in `exe.jpg`. The answer here is the opposite of the
//! one the model boundary gives: nothing is dropped or replaced, every offending
//! byte is spelled out in a form the terminal will only print.
//!
//! Everything takes raw bytes rather than `&str`, because invalid UTF-8 is one
//! of the things being escaped. Everything returns text, because after encoding
//! there is no such thing left.

use std::fmt::Write as _;

/// The escaped form of one source token.
///
/// Escaping is per-token rather than per-byte so that a multi-byte character is
/// judged as the character it is: `\u{202e}` and its three raw bytes are the
/// same threat, but only one of them can be recognized a byte at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    /// Already printable, and passes through byte for byte.
    Verbatim(&'a str),
    /// A byte that cannot begin a printable character, shown as `\xNN`.
    Byte(u8),
    /// A decodable character a terminal would not print, shown as `\u{NNNN}`.
    NonPrinting {
        /// Bytes consumed from the source.
        source_len: usize,
        /// What those bytes decoded to.
        scalar: char,
    },
}

impl<'a> Token<'a> {
    /// Reads the token beginning at `index`.
    ///
    /// Anything that does not decode is charged as a single byte, so a run of
    /// invalid bytes escapes one at a time rather than swallowing whatever
    /// follows it.
    fn next(raw: &'a [u8], index: usize) -> Self {
        let byte = raw[index];
        if byte < 0x20 || byte == 0x7f {
            return Self::Byte(byte);
        }

        let decoded = utf8_sequence_len(byte)
            .and_then(|len| raw.get(index..index + len))
            .and_then(|sequence| std::str::from_utf8(sequence).ok());
        let Some(text) = decoded else {
            return Self::Byte(byte);
        };
        let scalar = text.chars().next().expect("a decoded sequence holds one character");
        if is_non_printing(scalar) {
            return Self::NonPrinting {
                source_len: text.len(),
                scalar,
            };
        }
        Self::Verbatim(text)
    }

    /// Bytes this token consumed from the source.
    const fn source_len(&self) -> usize {
        match self {
            Self::Verbatim(text) => text.len(),
            Self::Byte(_) => 1,
            Self::NonPrinting { source_len, .. } => *source_len,
        }
    }

    fn write_to(&self, out: &mut String) {
        match self {
            Self::Verbatim(text) => out.push_str(text),
            Self::Byte(byte) => {
                let _ = write!(out, "\\x{byte:02x}");
            }
            Self::NonPrinting { scalar, .. } => {
                let _ = write!(out, "\\u{{{:04x}}}", *scalar as u32);
            }
        }
    }
}

/// How many bytes a UTF-8 sequence beginning with `byte` claims to be.
///
/// Claims, not is: `0xc0` says two and is still overlong. The decode that
/// follows is what settles it.
pub const fn utf8_sequence_len(byte: u8) -> Option<usize> {
    match byte {
        0x00..=0x7f => Some(1),
        0xc0..=0xdf => Some(2),
        0xe0..=0xef => Some(3),
        0xf0..=0xf7 => Some(4),
        _ => None,
    }
}

/// Whether a character occupies no cell a reader can see through.
///
/// The C1 block carries escape sequences of its own, and the rest are the
/// zero-width, joining and bidirectional-override characters that let a name
/// render as something other than what it is.
const fn is_non_printing(scalar: char) -> bool {
    matches!(
        scalar as u32,
        0x80..=0x9f | 0x200b..=0x200f | 0x2028..=0x202e | 0x2060..=0x206f | 0xfeff
    )
}

/// Text a terminal will print and not obey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalSafe {
    text: String,
    truncated: bool,
}

impl TerminalSafe {
    /// Stands in for what a byte ceiling left out.
    const MARKER: &'static str = "...";

    /// Escapes `raw`, keeping the result within `max_encoded_bytes`.
    ///
    /// The marker is charged against the ceiling rather than added to it, and
    /// the cut lands on a token boundary, so an escape is never delivered
    /// half-written as the literal text `\u{20` .
    #[must_use]
    pub fn encode(raw: &[u8], max_encoded_bytes: usize) -> Self {
        let marker = &Self::MARKER[..Self::MARKER.len().min(max_encoded_bytes)];
        let content_limit = max_encoded_bytes - marker.len();

        let mut text = String::new();
        let mut marker_boundary = 0;
        let mut truncated = false;
        let mut index = 0;
        while index < raw.len() {
            let token = Token::next(raw, index);
            let before = text.len();
            token.write_to(&mut text);
            if text.len() > max_encoded_bytes {
                text.truncate(before);
                truncated = true;
                break;
            }
            index += token.source_len();
            if text.len() <= content_limit {
                marker_boundary = text.len();
            }
        }

        if truncated {
            text.truncate(marker_boundary);
            text.push_str(marker);
        }
        Self { text, truncated }
    }

    /// The escaped text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the ceiling cut the source short.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.truncated
    }

    /// The escaped text, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.text
    }
}

/// Bounded, terminal-safe prose intended for one-line labels and previews.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProseDisplay {
    text: String,
    truncated: bool,
}

impl ProseDisplay {
    /// Encodes prose after collapsing ASCII whitespace runs to one space.
    #[must_use]
    pub fn encode(raw: &str, max_encoded_bytes: usize) -> Self {
        let mut flattened = String::with_capacity(raw.len());
        for word in raw.split(|scalar| matches!(scalar, ' ' | '\t'..='\r')) {
            if word.is_empty() {
                continue;
            }
            if !flattened.is_empty() {
                flattened.push(' ');
            }
            flattened.push_str(word);
        }
        let safe = TerminalSafe::encode(flattened.as_bytes(), max_encoded_bytes);
        Self {
            truncated: safe.was_truncated(),
            text: safe.into_string(),
        }
    }

    /// The normalized, escaped prose.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether the encoded ceiling cut the source short.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.truncated
    }

    /// The normalized, escaped prose, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.text
    }
}

/// Whether `raw` would survive [`TerminalSafe::encode`] byte for byte.
///
/// The question callers actually have is "may I show this as it is", so it is
/// answered without allocating the encoded form to compare against.
#[must_use]
pub fn is_terminal_safe(raw: &[u8]) -> bool {
    let mut index = 0;
    while index < raw.len() {
        let token = Token::next(raw, index);
        if !matches!(token, Token::Verbatim(_)) {
            return false;
        }
        index += token.source_len();
    }
    true
}

/// How many terminal cells the raw bytes would take once escaped.
///
/// Answers the question a caller has before deciding whether to escape at all,
/// so the encoded form is never built. The width is not the byte count: an
/// escaped control is four cells where the byte was one, and a character that
/// survives verbatim may be two cells wide.
#[must_use]
pub fn visible_width_when_escaped(raw: &[u8]) -> usize {
    // Measuring the token's own encoded form rather than deriving a width from
    // its kind keeps this from drifting away from the escaping it describes.
    let mut token_text = String::new();
    let mut width = 0;
    let mut index = 0;
    while index < raw.len() {
        let token = Token::next(raw, index);
        token_text.clear();
        token.write_to(&mut token_text);
        width += crate::width::visible_width(&token_text);
        index += token.source_len();
    }
    width
}

/// Text that has already been through terminal-safe escaping.
///
/// Clipping such text is not the same problem as clipping ordinary text. `\x1b`
/// is four characters that mean one thing, and a cut between the `x` and the
/// hex digits leaves `\x` in front of whatever followed, which reads as an
/// escape of something else entirely. So the unit of clipping here is the
/// escape token, not the character.
///
/// The type exists to carry that precondition. [`new`](Self::new) refuses text
/// that is not already safe, so a caller cannot reach the token-boundary
/// clipping with text that still needs escaping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Escaped<'a>(&'a str);

impl<'a> Escaped<'a> {
    /// Names text as already escaped, refusing it if it is not.
    #[must_use]
    pub fn new(text: &'a str) -> Option<Self> {
        is_terminal_safe(text.as_bytes()).then_some(Self(text))
    }

    /// The text as it stands.
    #[must_use]
    pub const fn as_str(self) -> &'a str {
        self.0
    }

    /// The longest leading run that fits, cut on an escape-token boundary.
    #[must_use]
    pub fn prefix_by_width(self, max_width: usize) -> &'a str {
        let mut width = 0;
        let mut end = 0;
        while end < self.0.len() {
            let token_end = (end + token_len(&self.0[end..])).min(self.0.len());
            let token_width = crate::width::visible_width(&self.0[end..token_end]);
            if width + token_width > max_width {
                break;
            }
            width += token_width;
            end = token_end;
        }
        &self.0[..end]
    }

    /// The longest trailing run that fits, cut on an escape-token boundary.
    #[must_use]
    pub fn suffix_by_width(self, max_width: usize) -> &'a str {
        let mut width = crate::width::visible_width(self.0);
        if width <= max_width {
            return self.0;
        }

        let mut start = 0;
        while start < self.0.len() && width > max_width {
            let token_len = token_len(&self.0[start..]);
            width = width.saturating_sub(crate::width::visible_width(&self.0[start..start + token_len]));
            start += token_len;
        }
        &self.0[start..]
    }
}

/// How many bytes of the escaped text belong to the token it starts with.
///
/// Falls back to one character when nothing that looks like an escape is there,
/// which is what the great majority of escaped text is.
fn token_len(encoded: &str) -> usize {
    let bytes = encoded.as_bytes();
    if let [b'\\', b'x', high, low, ..] = bytes
        && high.is_ascii_hexdigit()
        && low.is_ascii_hexdigit()
    {
        return 4;
    }
    if let [b'\\', b'u', b'{', rest @ ..] = bytes {
        // The ceiling matches the longest escape the encoder emits, so a stray
        // brace in ordinary text cannot make the scanner run away looking for a
        // close that never comes.
        const MAX_DIGITS: usize = 8;
        let digits = rest
            .iter()
            .take(MAX_DIGITS)
            .take_while(|byte| byte.is_ascii_hexdigit())
            .count();
        if digits > 0 && rest.get(digits) == Some(&b'}') {
            return 3 + digits + 1;
        }
    }
    encoded.chars().next().map_or(0, char::len_utf8)
}

/// Applies the same escaping across chunks that arrive separately.
///
/// A caller streaming a file in pages cannot decide about a character whose
/// bytes straddle two pages, and guessing costs either a spurious escape or a
/// raw byte reaching the terminal. At most one unfinished character is held
/// back; [`finish`](Self::finish) settles it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TerminalSafeEncoder {
    pending: [u8; 4],
    pending_len: usize,
}

impl TerminalSafeEncoder {
    /// Escapes what can be decided and holds back what cannot.
    pub fn push(&mut self, raw: &[u8], out: &mut String) {
        let mut index = 0;
        while self.pending_len > 0 {
            if self.emit_complete_pending(out) {
                continue;
            }
            let Some(&byte) = raw.get(index) else {
                return;
            };
            self.pending[self.pending_len] = byte;
            self.pending_len += 1;
            index += 1;
        }

        while index < raw.len() {
            let claimed = utf8_sequence_len(raw[index]).unwrap_or(1);
            if raw.len() - index < claimed {
                let rest = &raw[index..];
                self.pending[..rest.len()].copy_from_slice(rest);
                self.pending_len = rest.len();
                return;
            }
            let token = Token::next(raw, index);
            token.write_to(out);
            index += token.source_len();
        }
    }

    /// Escapes whatever was held back, as the end of input makes it decidable.
    pub fn finish(&mut self, out: &mut String) {
        while self.pending_len > 0 {
            self.emit_pending(out);
        }
    }

    /// Emits the held-back character once it is whole, reporting whether it was.
    fn emit_complete_pending(&mut self, out: &mut String) -> bool {
        let claimed = utf8_sequence_len(self.pending[0]).unwrap_or(1);
        if self.pending_len < claimed {
            return false;
        }
        self.emit_pending(out);
        true
    }

    fn emit_pending(&mut self, out: &mut String) {
        let token = Token::next(&self.pending[..self.pending_len], 0);
        token.write_to(out);
        let consumed = token.source_len();
        self.pending.copy_within(consumed..self.pending_len, 0);
        self.pending_len -= consumed;
    }
}

/// A path shortened from the left so its final component survives whole.
///
/// Paths are clipped from the front because the front is the part a reader can
/// reconstruct. Which directory a file sits in is a guess worth making; which
/// file is being written is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PathTail {
    text: String,
    basename_start: usize,
    source_truncated: bool,
}

/// Why a path could not be shortened to fit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PathTailError {
    /// There is no final component: the path is empty or all separators.
    #[error("a path with no final component has no tail to keep")]
    NoBasename,
    /// The final component alone, escaped, exceeds the ceiling.
    #[error("the path's final component does not fit in {max_encoded_bytes} encoded bytes")]
    BasenameTooLong {
        /// The ceiling that could not hold it.
        max_encoded_bytes: usize,
    },
}

impl PathTail {
    /// Stands in for the directories dropped from the front.
    const MARKER: &'static str = "\u{2026}";

    /// Escapes `raw` and keeps at most `max_encoded_bytes` of its tail.
    ///
    /// Fails rather than clipping the final component: a truncated filename in
    /// an approval prompt is worse than no prompt, because it reads as a
    /// different file that the reader would have approved.
    pub fn encode(raw: &[u8], max_encoded_bytes: usize) -> Result<Self, PathTailError> {
        let source_start = basename_source_start(raw).ok_or(PathTailError::NoBasename)?;
        let too_long = PathTailError::BasenameTooLong { max_encoded_bytes };

        let mut text = String::new();
        let mut boundaries = vec![0usize];
        let mut encoded_start = None;
        let mut index = 0;
        while index < raw.len() {
            if index == source_start {
                encoded_start = Some(text.len());
            }
            let token = Token::next(raw, index);
            token.write_to(&mut text);
            index += token.source_len();
            boundaries.push(text.len());
        }
        // A separator is never a continuation byte, so it never falls inside a
        // token, so the component after it always begins on a boundary.
        let basename_start = encoded_start.expect("a separator always ends a token");

        let basename_bytes = text.len() - basename_start;
        if basename_bytes > max_encoded_bytes {
            return Err(too_long);
        }
        if text.len() <= max_encoded_bytes {
            return Ok(Self {
                text,
                basename_start,
                source_truncated: false,
            });
        }
        if Self::MARKER.len() + basename_bytes > max_encoded_bytes {
            return Err(too_long);
        }

        let suffix_budget = max_encoded_bytes - Self::MARKER.len();
        let start = boundaries
            .into_iter()
            .find(|&boundary| text.len() - boundary <= suffix_budget)
            .expect("the last boundary retains nothing and so always fits");

        let mut tail = String::with_capacity(Self::MARKER.len() + text.len() - start);
        tail.push_str(Self::MARKER);
        tail.push_str(&text[start..]);
        Ok(Self {
            text: tail,
            basename_start: Self::MARKER.len() + basename_start - start,
            source_truncated: true,
        })
    }

    /// The escaped path, marker included.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// The final component, which is always present in full.
    #[must_use]
    pub fn basename(&self) -> &str {
        &self.text[self.basename_start..]
    }

    /// Where [`basename`](Self::basename) starts, for callers laying out columns.
    #[must_use]
    pub const fn basename_start(&self) -> usize {
        self.basename_start
    }

    /// Whether directories were dropped from the front.
    #[must_use]
    pub const fn was_truncated(&self) -> bool {
        self.source_truncated
    }

    /// The escaped path, owned.
    #[must_use]
    pub fn into_string(self) -> String {
        self.text
    }
}

/// Where the final component of `raw` begins, ignoring trailing separators.
///
/// It is not when the path ends in a separator.
fn basename_source_start(raw: &[u8]) -> Option<usize> {
    let mut end = raw.len();
    while end > 0 && raw[end - 1] == b'/' {
        end -= 1;
    }
    if end == 0 {
        return None;
    }
    Some(
        raw[..end]
            .iter()
            .rposition(|&byte| byte == b'/')
            .map_or(0, |slash| slash + 1),
    )
}

/// Reports whether a byte stream is UTF-8 without holding it all at once.
///
/// Split from the encoder because the callers differ: one is deciding what to
/// show, the other is deciding whether a file may be read as text at all, and
/// the second must reject a stream that simply stops mid-character.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Utf8Validator {
    pending: [u8; 4],
    pending_len: usize,
}

/// The stream is not UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the byte stream is not valid UTF-8")]
pub struct InvalidUtf8;

impl Utf8Validator {
    /// Validates a chunk, carrying an unfinished character into the next one.
    pub fn push(&mut self, bytes: &[u8]) -> Result<(), InvalidUtf8> {
        let mut index = 0;
        if self.pending_len > 0 {
            let claimed = utf8_sequence_len(self.pending[0]).ok_or(InvalidUtf8)?;
            let copied = (claimed - self.pending_len).min(bytes.len());
            self.pending[self.pending_len..self.pending_len + copied].copy_from_slice(&bytes[..copied]);
            self.pending_len += copied;
            index += copied;
            if self.pending_len < claimed {
                return Ok(());
            }
            std::str::from_utf8(&self.pending[..claimed]).map_err(|_| InvalidUtf8)?;
            self.pending_len = 0;
        }

        while index < bytes.len() {
            let claimed = utf8_sequence_len(bytes[index]).ok_or(InvalidUtf8)?;
            let Some(sequence) = bytes.get(index..index + claimed) else {
                let rest = &bytes[index..];
                self.pending[..rest.len()].copy_from_slice(rest);
                self.pending_len = rest.len();
                return Ok(());
            };
            std::str::from_utf8(sequence).map_err(|_| InvalidUtf8)?;
            index += claimed;
        }
        Ok(())
    }

    /// Rejects a stream that ended part-way through a character.
    pub fn finish(&self) -> Result<(), InvalidUtf8> {
        if self.pending_len == 0 {
            Ok(())
        } else {
            Err(InvalidUtf8)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_CEILING: usize = usize::MAX;

    fn encoded(raw: &[u8]) -> String {
        TerminalSafe::encode(raw, NO_CEILING).into_string()
    }

    #[test]
    fn controls_line_breaks_and_invalid_bytes_are_all_spelled_out() {
        let raw = b"A\x1b[31m\n\r\x07\x7fB\xff";
        let safe = TerminalSafe::encode(raw, 128);
        assert_eq!(safe.as_str(), "A\\x1b[31m\\x0a\\x0d\\x07\\x7fB\\xff");
        assert!(!safe.was_truncated());
        assert!(!safe.as_str().contains('\x1b'));
        assert!(!safe.as_str().contains('\n'));
    }

    #[test]
    fn prose_display_collapses_ascii_whitespace_and_escapes_other_controls() {
        let display = ProseDisplay::encode(" \talpha\n\r\nbeta\x07 end ", 128);

        assert_eq!(display.as_str(), "alpha beta\\x07 end");
        assert!(!display.was_truncated());
    }

    #[test]
    fn prose_display_stays_within_its_encoded_byte_ceiling() {
        let display = ProseDisplay::encode("alpha beta gamma", 8);

        assert!(display.as_str().len() <= 8);
        assert!(display.was_truncated());
    }

    #[test]
    fn prose_display_applies_the_byte_budget_after_flattening() {
        let display = ProseDisplay::encode("one  two\nthree", 8);

        assert_eq!(display.as_str(), "one t...");
        assert!(display.was_truncated());
    }

    #[test]
    fn prose_display_reads_multiline_json_on_one_line() {
        let display = ProseDisplay::encode("  {\n  \"success\": false,\r\n\t\"info\": \"nope\"}\n", 256);

        assert_eq!(display.as_str(), "{ \"success\": false, \"info\": \"nope\"}");
        assert!(!display.was_truncated());
    }

    #[test]
    fn prose_display_still_escapes_dangerous_controls_and_collapses_blank_input() {
        let display = ProseDisplay::encode("a\x1b[31m\nb\x07", 256);
        assert_eq!(display.as_str(), "a\\x1b[31m b\\x07");
        assert!(!display.as_str().contains('\x1b'));

        assert_eq!(ProseDisplay::encode(" \n\t\r\n ", 256).as_str(), "");
    }

    #[test]
    fn asking_whether_text_is_safe_agrees_with_encoding_it() {
        for raw in [
            &b"src/main.zig"[..],
            "\u{c4}rger-file.txt".as_bytes(),
            "emoji-\u{1f600}.txt".as_bytes(),
            b"escape-\x1b[2J.txt",
            b"line\nbreak",
            "c1-\u{80}".as_bytes(),
            b"invalid-\xff",
        ] {
            assert_eq!(
                is_terminal_safe(raw),
                encoded(raw).as_bytes() == raw,
                "disagreement on {raw:?}"
            );
        }
    }

    #[test]
    fn every_byte_value_becomes_printable_utf8() {
        let raw: Vec<u8> = (0..=255).collect();
        let safe = TerminalSafe::encode(&raw, 2048);
        assert!(!safe.was_truncated());
        assert!(
            safe.as_str().bytes().all(|byte| byte >= 0x20 && byte != 0x7f),
            "an escaped stream still held a control byte"
        );
    }

    #[test]
    fn a_c1_control_is_escaped_as_the_character_it_decodes_to() {
        assert_eq!(encoded("\u{80}".as_bytes()), "\\u{0080}");
        assert_eq!(encoded("\u{202e}".as_bytes()), "\\u{202e}");
        assert_eq!(encoded("\u{feff}".as_bytes()), "\\u{feff}");
    }

    #[test]
    fn a_ceiling_reserves_room_for_the_marker_it_will_need() {
        let safe = TerminalSafe::encode(b"abcdef", 5);
        assert_eq!(safe.as_str(), "ab...");
        assert!(safe.was_truncated());
    }

    #[test]
    fn a_cut_never_lands_inside_an_escape() {
        // The escape for 0xff is four bytes, so a ceiling of six can hold the
        // marker and one whole escape but not two.
        let safe = TerminalSafe::encode(b"\xff\xff", 6);
        assert_eq!(safe.as_str(), "...");
        assert!(safe.was_truncated());

        let safe = TerminalSafe::encode(b"\xff\xff", 7);
        assert_eq!(safe.as_str(), "\\xff...");
    }

    #[test]
    fn text_that_fits_is_not_marked_truncated() {
        let safe = TerminalSafe::encode(b"abc", 3);
        assert_eq!(safe.as_str(), "abc");
        assert!(!safe.was_truncated());
    }

    #[test]
    fn chunked_encoding_matches_whole_slice_encoding_at_every_split() {
        let raw = b"head\xf0\x9f\x98\x80\x1b[31m\n\xc2\x80\xfftail";
        let expected = encoded(raw);

        for split in 0..=raw.len() {
            let mut out = String::new();
            let mut encoder = TerminalSafeEncoder::default();
            encoder.push(&raw[..split], &mut out);
            encoder.push(&raw[split..], &mut out);
            encoder.finish(&mut out);
            assert_eq!(out, expected, "split at {split}");
            assert!(!out.contains('\x1b'), "split at {split} leaked an escape");
        }
    }

    #[test]
    fn a_character_arriving_one_byte_at_a_time_is_still_one_character() {
        let raw = "\u{1f600}".as_bytes();
        let mut out = String::new();
        let mut encoder = TerminalSafeEncoder::default();
        for byte in raw {
            encoder.push(std::slice::from_ref(byte), &mut out);
        }
        encoder.finish(&mut out);
        assert_eq!(out, "\u{1f600}");
    }

    #[test]
    fn a_stream_ending_mid_character_escapes_the_bytes_it_has() {
        let mut out = String::new();
        let mut encoder = TerminalSafeEncoder::default();
        encoder.push(b"a\xe2\x82", &mut out);
        assert_eq!(out, "a", "an undecided character is held back");
        encoder.finish(&mut out);
        assert_eq!(out, "a\\xe2\\x82");
    }

    #[test]
    fn split_sequences_validate_and_bad_ones_do_not() {
        let mut valid = Utf8Validator::default();
        valid.push(&[b'a', 0xe2]).expect("a lead byte is not yet wrong");
        valid.push(&[0x82]).expect("still incomplete");
        valid.push(&[0xac, b'\n']).expect("completed");
        valid.finish().expect("nothing left over");

        let mut invalid = Utf8Validator::default();
        assert_eq!(invalid.push(&[0x80]), Err(InvalidUtf8));

        let mut incomplete = Utf8Validator::default();
        incomplete.push(&[0xe2, 0x82]).expect("incomplete so far");
        assert_eq!(
            incomplete.finish(),
            Err(InvalidUtf8),
            "a stream that stops mid-character is not text"
        );
    }

    #[test]
    fn an_overlong_encoding_is_rejected_rather_than_decoded() {
        let mut validator = Utf8Validator::default();
        assert_eq!(validator.push(&[0xc0, 0xaf]), Err(InvalidUtf8));
        assert_eq!(encoded(&[0xc0, 0xaf]), "\\xc0\\xaf");
    }

    #[test]
    fn a_long_path_keeps_its_final_component_whole() {
        let raw = format!("/{}/note.txt", "a".repeat(5 * 1024));
        let tail = PathTail::encode(raw.as_bytes(), 64).expect("the basename fits");
        assert!(tail.was_truncated());
        assert!(tail.as_str().starts_with('\u{2026}'));
        assert_eq!(tail.basename(), "note.txt");
        assert!(tail.as_str().len() <= 64);
    }

    #[test]
    fn the_retained_capacity_is_filled_to_a_token_boundary() {
        let budget = "\u{2026}".len() + "def/note.txt".len();
        let tail = PathTail::encode(b"/abcdef/note.txt", budget).expect("fits");
        assert_eq!(tail.as_str(), "\u{2026}def/note.txt");
        assert_eq!(tail.as_str().len(), budget);
        assert_eq!(tail.basename(), "note.txt");
    }

    #[test]
    fn a_basename_that_cannot_fit_is_refused_rather_than_clipped() {
        assert_eq!(
            PathTail::encode(b"/dir/very-long-name.txt", 8),
            Err(PathTailError::BasenameTooLong { max_encoded_bytes: 8 })
        );
    }

    #[test]
    fn a_path_exactly_at_the_ceiling_is_kept_and_one_byte_over_is_refused() {
        let exact = vec![b'x'; 4 * 1024];
        let tail = PathTail::encode(&exact, 4 * 1024).expect("exactly fits");
        assert_eq!(tail.as_str().len(), 4 * 1024);
        assert_eq!(tail.basename_start(), 0);
        assert!(!tail.was_truncated());

        let over = vec![b'y'; 4 * 1024 + 1];
        assert!(PathTail::encode(&over, 4 * 1024).is_err());
    }

    #[test]
    fn hostile_bytes_in_a_basename_survive_as_whole_escape_tokens() {
        let tail = PathTail::encode(b"/prefix/\x1b\xf0\x28\x8c\x28.txt", 24).expect("fits");
        assert!(!tail.as_str().contains('\x1b'));
        assert_eq!(tail.basename(), "\\x1b\\xf0(\\x8c(.txt");
    }

    fn escaped(text: &str) -> Escaped<'_> {
        Escaped::new(text).expect("the test inputs are already escaped")
    }

    #[test]
    fn a_trailing_run_of_escaped_text_keeps_whole_escapes() {
        assert_eq!(
            escaped("prefix/\\x1b/name.txt").suffix_by_width("/name.txt".len()),
            "/name.txt"
        );
        assert_eq!(
            escaped("prefix/\\u{0080}/name").suffix_by_width("\\u{0080}/name".len()),
            "\\u{0080}/name"
        );
        assert_eq!(escaped("prefix/\u{1f600}/x").suffix_by_width(4), "\u{1f600}/x");
    }

    #[test]
    fn a_leading_run_of_escaped_text_keeps_whole_escapes() {
        assert_eq!(escaped("prefix/\\x1b/name.txt").prefix_by_width(11), "prefix/\\x1b");
        assert_eq!(escaped("\\u{0080}/name").prefix_by_width(8), "\\u{0080}");
        assert_eq!(escaped("\u{1f600}/xyz").prefix_by_width(4), "\u{1f600}/x");
    }

    #[test]
    fn a_cut_never_lands_between_a_backslash_and_its_digits() {
        let encoded = TerminalSafe::encode(b"a\x1b\x07\xffb", 64);
        let text = escaped(encoded.as_str());
        for budget in 0..=crate::width::visible_width(encoded.as_str()) {
            let prefix = text.prefix_by_width(budget);
            let suffix = text.suffix_by_width(budget);
            assert!(
                is_terminal_safe(prefix.as_bytes()) && is_terminal_safe(suffix.as_bytes()),
                "budget {budget} split an escape: {prefix:?} / {suffix:?}"
            );
            assert!(!prefix.ends_with('\\'), "budget {budget} kept a bare backslash");
            assert!(encoded.as_str().ends_with(suffix));
            assert!(crate::width::visible_width(prefix) <= budget);
            assert!(crate::width::visible_width(suffix) <= budget);
        }
    }

    #[test]
    fn text_that_still_needs_escaping_is_refused_as_escaped() {
        assert!(Escaped::new("plain/name.txt").is_some());
        assert!(Escaped::new("bell\u{7}here").is_none());
    }

    #[test]
    fn a_width_can_be_had_without_building_the_escaped_form() {
        for raw in [
            &b"plain"[..],
            b"a\x1b[31m",
            b"\x07\x7f",
            b"\xff\xf0(",
            b"\xe6\xbc\xa2ab",
            "\u{1f600}x".as_bytes(),
            b"\xc2\x80",
        ] {
            let encoded = TerminalSafe::encode(raw, 4096);
            assert_eq!(
                visible_width_when_escaped(raw),
                crate::width::visible_width(encoded.as_str()),
                "measuring {raw:?}"
            );
        }
    }

    #[test]
    fn a_path_ending_in_a_separator_still_points_at_its_final_component() {
        let tail = PathTail::encode(b"/alpha/beta/", 64).expect("fits");
        assert_eq!(tail.as_str(), "/alpha/beta/");
        assert_eq!(
            tail.basename(),
            "beta/",
            "a trailing separator must not produce a basename suffix index"
        );
    }

    #[test]
    fn a_path_that_is_only_separators_has_no_tail_to_keep() {
        assert_eq!(PathTail::encode(b"/", 64), Err(PathTailError::NoBasename));
        assert_eq!(PathTail::encode(b"///", 64), Err(PathTailError::NoBasename));
        assert_eq!(PathTail::encode(b"", 64), Err(PathTailError::NoBasename));
    }
}
