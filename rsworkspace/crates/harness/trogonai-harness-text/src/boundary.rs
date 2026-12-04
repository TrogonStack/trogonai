//! UTF-8 safe cut points.
//!
//! Truncation is where text handling goes wrong quietly: a cut inside a
//! multi-byte character produces bytes no decoder accepts, and the damage shows
//! up far from the cut. Every function here moves a byte index to the nearest
//! character boundary first.

use std::borrow::Cow;

/// The nearest character boundary at or before `index`, clamped to the text.
#[must_use]
pub fn backward_boundary(text: &str, index: usize) -> usize {
    let mut end = index.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// The nearest character boundary at or after `index`, clamped to the text.
#[must_use]
pub fn forward_boundary(text: &str, index: usize) -> usize {
    let mut start = index.min(text.len());
    while !text.is_char_boundary(start) {
        start += 1;
    }
    start
}

/// How much of `bytes` to keep so it does not end partway through a UTF-8
/// character.
///
/// For a buffer cut off at a byte budget rather than at a character. Bytes that
/// are not UTF-8 at all are left as they are: only a character that was started
/// and not finished is dropped.
#[must_use]
pub fn utf8_prefix_end(bytes: &[u8]) -> usize {
    let len = bytes.len();
    for back in 1..=len.min(4) {
        let start = len - back;
        let width = match bytes[start] {
            0x80..=0xBF => continue,
            0xC0..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF7 => 4,
            _ => return len,
        };
        return if back < width { start } else { len };
    }
    len
}

/// Where to start in `bytes` so they do not begin partway through a UTF-8
/// character.
///
/// For the last bytes of a stream, whose first byte may be the middle of a
/// character the window slid past.
#[must_use]
pub fn utf8_suffix_start(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .take(3)
        .take_while(|byte| (0x80..=0xBF).contains(*byte))
        .count()
}

/// The longest prefix of `text` that fits in `max_bytes` without splitting a
/// character.
#[must_use]
pub fn prefix_by_bytes(text: &str, max_bytes: usize) -> &str {
    &text[..backward_boundary(text, max_bytes)]
}

/// The longest prefix of `text` that fits in `max_bytes` and ends a line.
///
/// A cut in the middle of a line reads as a line the writer never wrote, which
/// is worse than a line that is missing: the reader cannot tell the two apart.
/// So when the text has to be cut at all, the cut lands after the last newline
/// that fits. Text with no newline before the cut has no line to end on and is
/// cut at the character boundary instead.
#[must_use]
pub fn line_safe_prefix(text: &str, max_bytes: usize) -> &str {
    let prefix = prefix_by_bytes(text, max_bytes);
    if prefix.len() == text.len() {
        return text;
    }
    match prefix.rfind('\n') {
        Some(newline) => &prefix[..=newline],
        None => prefix,
    }
}

/// Normalizes CRLF and lone CR to LF.
///
/// Borrows when the text already uses LF alone, which is the common case.
#[must_use]
pub fn normalize_line_endings(text: &str) -> Cow<'_, str> {
    if !text.contains('\r') {
        return Cow::Borrowed(text);
    }

    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(carriage) = rest.find('\r') {
        out.push_str(&rest[..carriage]);
        out.push('\n');
        rest = &rest[carriage + 1..];
        if let Some(tail) = rest.strip_prefix('\n') {
            rest = tail;
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Which half keeps the odd byte when the retained budget cannot split evenly.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HeadRounding {
    /// The tail keeps it.
    Down,
    /// The head keeps it.
    Up,
}

/// A byte ceiling for text that keeps both ends and names what it dropped.
///
/// The head and tail both survive because the two ends of a long output are
/// where the answer usually is: what a command was asked to do, and what it
/// finally said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeadTailBudget<'m> {
    /// Ceiling on the whole result, marker included.
    pub max_content_bytes: usize,
    /// Stands in for what was dropped.
    pub marker: &'m str,
    /// Where the odd byte goes.
    pub head_rounding: HeadRounding,
}

impl<'m> HeadTailBudget<'m> {
    /// Applies the budget, borrowing when the text already fits.
    ///
    /// Every cut stays on a UTF-8 boundary, including a marker larger than the available
    /// budget.
    #[must_use]
    pub fn apply<'t>(&self, text: &'t str) -> Cow<'t, str>
    where
        'm: 't,
    {
        if text.len() <= self.max_content_bytes {
            return Cow::Borrowed(text);
        }
        if self.max_content_bytes <= self.marker.len() {
            return Cow::Borrowed(prefix_by_bytes(self.marker, self.max_content_bytes));
        }

        let retained = self.max_content_bytes - self.marker.len();
        let head_bytes = match self.head_rounding {
            HeadRounding::Down => retained / 2,
            HeadRounding::Up => retained.div_ceil(2),
        };
        let tail_bytes = retained - head_bytes;
        let head_end = backward_boundary(text, head_bytes);
        let tail_start = forward_boundary(text, text.len() - tail_bytes);

        let mut out = String::with_capacity(self.max_content_bytes);
        out.push_str(&text[..head_end]);
        out.push_str(self.marker);
        out.push_str(&text[tail_start..]);
        Cow::Owned(out)
    }
}

#[cfg(test)]
mod tests;
