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
mod tests {
    use super::*;

    const ACCENTED: &str = "ab\u{e9}z";

    #[test]
    fn backward_boundary_snaps_to_the_character_start() {
        assert_eq!(backward_boundary(ACCENTED, 0), 0);
        assert_eq!(backward_boundary(ACCENTED, 2), 2);
        assert_eq!(backward_boundary(ACCENTED, 3), 2);
        assert_eq!(backward_boundary(ACCENTED, 4), 4);
        assert_eq!(backward_boundary(ACCENTED, ACCENTED.len() + 3), ACCENTED.len());
    }

    #[test]
    fn forward_boundary_snaps_past_the_character_tail() {
        assert_eq!(forward_boundary(ACCENTED, 0), 0);
        assert_eq!(forward_boundary(ACCENTED, 2), 2);
        assert_eq!(forward_boundary(ACCENTED, 3), 4);
        assert_eq!(forward_boundary(ACCENTED, 4), 4);
        assert_eq!(forward_boundary(ACCENTED, ACCENTED.len() + 3), ACCENTED.len());
    }

    #[test]
    fn a_prefix_keeps_whole_characters() {
        assert_eq!(prefix_by_bytes(ACCENTED, 0), "");
        assert_eq!(prefix_by_bytes(ACCENTED, 3), "ab");
        assert_eq!(prefix_by_bytes(ACCENTED, 4), "ab\u{e9}");
        assert_eq!(prefix_by_bytes(ACCENTED, ACCENTED.len()), ACCENTED);
    }

    #[test]
    fn a_cut_text_ends_on_the_last_whole_line_that_fits() {
        assert_eq!(line_safe_prefix("one\ntwo\n", 7), "one\n");
        assert_eq!(line_safe_prefix("one\ntwo\n", 4), "one\n");
        assert_eq!(line_safe_prefix("one\ntwo\n", 3), "one");
    }

    #[test]
    fn a_text_that_fits_is_returned_whole_even_without_a_final_newline() {
        assert_eq!(line_safe_prefix("one\ntwo", 7), "one\ntwo");
        assert_eq!(line_safe_prefix("one\ntwo", 99), "one\ntwo");
        assert_eq!(line_safe_prefix("", 0), "");
    }

    #[test]
    fn a_cut_without_a_line_to_end_on_still_keeps_whole_characters() {
        assert_eq!(line_safe_prefix(ACCENTED, 3), "ab");
        assert_eq!(line_safe_prefix("\u{e9}clair", 1), "");
        assert_eq!(line_safe_prefix("\u{e9}clair", 2), "\u{e9}");
    }

    #[test]
    fn line_endings_collapse_to_line_feeds() {
        for (input, expected) in [
            ("", ""),
            ("alpha\nbeta", "alpha\nbeta"),
            ("alpha\r\nbeta", "alpha\nbeta"),
            ("alpha\rbeta", "alpha\nbeta"),
            ("\r\n\r\n", "\n\n"),
            ("\r\r\n\n", "\n\n\n"),
            ("\u{e9}\r\n\u{1f642}\r\u{5c3e}", "\u{e9}\n\u{1f642}\n\u{5c3e}"),
        ] {
            assert_eq!(normalize_line_endings(input), expected, "input {input:?}");
        }
    }

    #[test]
    fn text_within_budget_is_borrowed() {
        let budget = HeadTailBudget {
            max_content_bytes: 64,
            marker: "...",
            head_rounding: HeadRounding::Down,
        };
        assert!(matches!(budget.apply("short"), Cow::Borrowed("short")));
    }

    #[test]
    fn both_ends_survive_a_cut() {
        let budget = HeadTailBudget {
            max_content_bytes: 13,
            marker: "[cut]",
            head_rounding: HeadRounding::Up,
        };
        assert_eq!(budget.apply("abcdefghijklmnopqrstuvwxyz"), "abcd[cut]wxyz");
    }

    #[test]
    fn rounding_decides_which_half_keeps_the_odd_byte() {
        let text = "abcdefghijklmnop";
        let down = HeadTailBudget {
            max_content_bytes: 8,
            marker: "-",
            head_rounding: HeadRounding::Down,
        };
        let up = HeadTailBudget {
            max_content_bytes: 8,
            marker: "-",
            head_rounding: HeadRounding::Up,
        };
        assert_eq!(down.apply(text), "abc-mnop");
        assert_eq!(up.apply(text), "abcd-nop");
    }

    #[test]
    fn a_cut_never_splits_a_character() {
        let budget = HeadTailBudget {
            max_content_bytes: 12,
            marker: "..",
            head_rounding: HeadRounding::Down,
        };
        let text = "\u{1f642}".repeat(8);
        let out = budget.apply(&text);
        assert_eq!(out, "\u{1f642}..\u{1f642}");
        assert!(std::str::from_utf8(out.as_bytes()).is_ok());
    }

    #[test]
    fn a_budget_smaller_than_its_marker_yields_a_clipped_marker() {
        let budget = HeadTailBudget {
            max_content_bytes: 2,
            marker: "[cut]",
            head_rounding: HeadRounding::Down,
        };
        assert_eq!(budget.apply("abcdefgh"), "[c");
    }

    #[test]
    fn a_clipped_marker_is_never_split_mid_codepoint() {
        let budget = HeadTailBudget {
            max_content_bytes: 2,
            marker: "\u{2026}cut",
            head_rounding: HeadRounding::Down,
        };
        assert_eq!(
            budget.apply("abcdefgh"),
            "",
            "two bytes cannot hold the marker's first codepoint"
        );

        let budget = HeadTailBudget {
            max_content_bytes: 4,
            marker: "\u{2026}cut",
            head_rounding: HeadRounding::Down,
        };
        assert_eq!(budget.apply("abcdefgh"), "\u{2026}c");
    }
}
