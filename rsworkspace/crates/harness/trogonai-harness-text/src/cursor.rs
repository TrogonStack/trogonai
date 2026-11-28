//! Where a cursor lands when somebody presses an arrow key.
//!
//! What counts as one character is [`crate::width::display_unit_at`]'s answer,
//! not a code point: a cursor walking past a family emoji or a flag moves over
//! the whole sequence, because moving over part of one leaves the terminal
//! drawing something nobody typed.

use crate::width::display_unit_at;

/// A position in a stretch of editable text.
///
/// Positions are byte offsets, and every offset a [`TextCursor`] reports sits on
/// a character boundary, so the text either side of one is always text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextCursor<'t> {
    text: &'t str,
    at: usize,
}

impl<'t> TextCursor<'t> {
    /// A cursor at `at` in `text`.
    ///
    /// An offset past the end sits at the end, and one inside a character sits at that
    /// character's start.
    #[must_use]
    pub fn new(text: &'t str, at: usize) -> Self {
        Self {
            text,
            at: crate::boundary::backward_boundary(text, at),
        }
    }

    /// Where the cursor sits.
    #[must_use]
    pub const fn at(self) -> usize {
        self.at
    }

    /// The text the cursor is in.
    #[must_use]
    pub const fn text(self) -> &'t str {
        self.text
    }

    /// Whether there is nothing before the cursor.
    #[must_use]
    pub const fn is_at_start(self) -> bool {
        self.at == 0
    }

    /// Whether there is nothing after the cursor.
    #[must_use]
    pub const fn is_at_end(self) -> bool {
        self.at == self.text.len()
    }

    /// The text before the cursor.
    #[must_use]
    pub fn before(self) -> &'t str {
        &self.text[..self.at]
    }

    /// The text from the cursor on.
    #[must_use]
    pub fn after(self) -> &'t str {
        &self.text[self.at..]
    }

    const fn moved_to(self, at: usize) -> Self {
        Self { text: self.text, at }
    }

    /// Past the character the cursor is on.
    ///
    /// A character here is everything the terminal draws as one glyph: the base
    /// character plus the combining marks, joiners and variation selectors that
    /// take no cells of their own. A control byte is always its own character,
    /// so a combining mark stranded after a newline is not absorbed into it.
    #[must_use]
    pub fn next_character(self) -> Self {
        if self.is_at_end() {
            return self;
        }
        let mut end = self.at + display_unit_at(self.text, self.at).byte_len().max(1);
        if is_control_boundary(self.text, self.at) {
            return self.moved_to(end.min(self.text.len()));
        }
        while end < self.text.len() {
            let continuation = display_unit_at(self.text, end);
            if continuation.cell_width() != 0 || is_control_boundary(self.text, end) {
                break;
            }
            end += continuation.byte_len().max(1);
        }
        self.moved_to(end.min(self.text.len()))
    }

    /// The start of the character before the cursor.
    ///
    /// Walked forward from the start of the text rather than backward from here,
    /// because what a character is depends on what precedes it: the bytes before
    /// a combining mark decide whether the mark joins them or stands alone.
    #[must_use]
    pub fn previous_character(self) -> Self {
        if self.is_at_start() {
            return self;
        }
        let mut current = self.moved_to(0);
        let mut previous = current;
        while current.at < self.at {
            previous = current;
            let next = current.next_character();
            if next.at >= self.at {
                return previous;
            }
            current = next;
        }
        previous
    }

    /// The start of the word before the cursor.
    #[must_use]
    pub fn previous_word(self) -> Self {
        let mut cursor = self;
        while !cursor.is_at_start() {
            let previous = cursor.previous_character();
            if is_word_character_at(self.text, previous.at) {
                break;
            }
            cursor = previous;
        }
        while !cursor.is_at_start() {
            let previous = cursor.previous_character();
            if !is_word_character_at(self.text, previous.at) {
                break;
            }
            cursor = previous;
        }
        cursor
    }

    /// The end of the word after the cursor.
    #[must_use]
    pub fn next_word(self) -> Self {
        let mut cursor = self;
        while !cursor.is_at_end() && !is_word_character_at(self.text, cursor.at) {
            cursor = cursor.next_character();
        }
        while !cursor.is_at_end() && is_word_character_at(self.text, cursor.at) {
            cursor = cursor.next_character();
        }
        cursor
    }

    /// How far a delete-word-right reaches.
    ///
    /// Not [`Self::next_word`]: deleting takes the word the cursor is on and the
    /// separators after it, so a second press starts on a word rather than on
    /// the space in front of one.
    #[must_use]
    pub fn word_deletion_end(self) -> Self {
        let mut cursor = self;
        while !cursor.is_at_end() && is_word_character_at(self.text, cursor.at) {
            cursor = cursor.next_character();
        }
        while !cursor.is_at_end() && !is_word_character_at(self.text, cursor.at) {
            cursor = cursor.next_character();
        }
        cursor
    }

    /// The start of the line the cursor is on.
    #[must_use]
    pub fn line_start(self) -> Self {
        self.moved_to(line_start(self.text, self.at))
    }

    /// The end of the line the cursor is on, before its newline.
    #[must_use]
    pub fn line_end(self) -> Self {
        self.moved_to(line_end(self.text, self.at))
    }

    /// The start of the token before the cursor, within its own line.
    ///
    /// A token is whatever whitespace does not separate, which is what a shell
    /// word looks like and not what [`Self::previous_word`] answers: the two
    /// differ over punctuation, and a path deleted a word at a time comes apart
    /// at every slash.
    ///
    /// Deriving it here is what stops a third caller passing something else.
    #[must_use]
    pub fn previous_token_in_line(self) -> Self {
        let lower = line_start(self.text, self.at).min(self.at);
        let mut cursor = self;
        while cursor.at > lower {
            let previous = cursor.previous_character();
            if !is_whitespace_character_at(self.text, previous.at) {
                break;
            }
            cursor = previous;
        }
        while cursor.at > lower {
            let previous = cursor.previous_character();
            if is_whitespace_character_at(self.text, previous.at) {
                break;
            }
            cursor = previous;
        }
        cursor
    }

    /// The start of the paragraph before the cursor.
    ///
    /// A paragraph is a run of lines with something on them, so a cursor already
    /// on the first line of one moves to the paragraph above rather than staying
    /// put.
    #[must_use]
    pub fn previous_paragraph(self) -> Self {
        let mut start = line_start(self.text, self.at);
        while line_is_blank(self.text, start, line_end(self.text, start)) {
            match previous_line_start(self.text, start) {
                Some(previous) => start = previous,
                None => return self.moved_to(0),
            }
        }

        let paragraph_start = paragraph_top(self.text, start);
        if self.at > paragraph_start {
            return self.moved_to(paragraph_start);
        }

        let Some(mut previous) = previous_line_start(self.text, paragraph_start) else {
            return self.moved_to(0);
        };
        while line_is_blank(self.text, previous, line_end(self.text, previous)) {
            match previous_line_start(self.text, previous) {
                Some(candidate) => previous = candidate,
                None => return self.moved_to(0),
            }
        }
        self.moved_to(paragraph_top(self.text, previous))
    }

    /// The start of the paragraph after the cursor.
    #[must_use]
    pub fn next_paragraph(self) -> Self {
        let mut start = line_start(self.text, self.at);
        let mut end = line_end(self.text, start);

        while !line_is_blank(self.text, start, end) {
            if end == self.text.len() {
                return self.moved_to(self.text.len());
            }
            start = end + 1;
            end = line_end(self.text, start);
        }
        while line_is_blank(self.text, start, end) {
            if end == self.text.len() {
                return self.moved_to(self.text.len());
            }
            start = end + 1;
            end = line_end(self.text, start);
        }
        self.moved_to(start)
    }
}

/// Whether a character is one a word is made of.
///
/// ASCII letters, digits and the underscore, plus everything from `À` on, which
/// is coarse and deliberate: a word boundary that followed each script's own
/// rules would need those rules for every script, and the cost of being wrong
/// here is one keystroke. It does mean an emoji counts as a word character.
#[must_use]
pub fn is_word_character(scalar: char) -> bool {
    matches!(scalar, '_' | 'a'..='z' | 'A'..='Z' | '0'..='9') || scalar >= '\u{c0}'
}

fn scalar_at(text: &str, at: usize) -> Option<char> {
    text.get(at..).and_then(|rest| rest.chars().next())
}

fn is_control_boundary(text: &str, at: usize) -> bool {
    scalar_at(text, at).is_some_and(|scalar| scalar < '\u{20}' || scalar == '\u{7f}')
}

fn is_whitespace_character_at(text: &str, at: usize) -> bool {
    scalar_at(text, at).is_some_and(|scalar| matches!(scalar, ' ' | '\t' | '\n' | '\r' | '\u{0b}' | '\u{0c}'))
}

fn is_word_character_at(text: &str, at: usize) -> bool {
    scalar_at(text, at).is_some_and(is_word_character)
}

fn line_start(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let mut start = at.min(bytes.len());
    while start > 0 && bytes[start - 1] != b'\n' {
        start -= 1;
    }
    start
}

fn line_end(text: &str, at: usize) -> usize {
    let bytes = text.as_bytes();
    let mut end = at.min(bytes.len());
    while end < bytes.len() && bytes[end] != b'\n' {
        end += 1;
    }
    end
}

fn line_is_blank(text: &str, start: usize, end: usize) -> bool {
    text.as_bytes()[start..end]
        .iter()
        .all(|byte| matches!(byte, b' ' | b'\t' | b'\r'))
}

fn previous_line_start(text: &str, start: usize) -> Option<usize> {
    if start == 0 {
        return None;
    }
    Some(line_start(text, start - 1))
}

fn paragraph_top(text: &str, line: usize) -> usize {
    let mut top = line;
    while let Some(candidate) = previous_line_start(text, top) {
        if line_is_blank(text, candidate, line_end(text, candidate)) {
            break;
        }
        top = candidate;
    }
    top
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str, index: usize) -> TextCursor<'_> {
        TextCursor::new(text, index)
    }

    fn find(text: &str, needle: &str) -> usize {
        text.find(needle).expect("the fixture contains the needle")
    }

    #[test]
    fn a_cursor_steps_over_a_whole_drawn_character() {
        for (text, character) in [
            ("Ae\u{301}B", "e\u{301}"),
            ("A🇺🇸B", "🇺🇸"),
            ("A👍🏽B", "👍🏽"),
            ("A👨‍👩‍👧‍👦B", "👨‍👩‍👧‍👦"),
        ] {
            let past = 1 + character.len();
            assert_eq!(at(text, 1).next_character().at(), past, "{text}");
            assert_eq!(at(text, past).previous_character().at(), 1, "{text}");
        }
    }

    #[test]
    fn a_cursor_steps_over_ascii_and_precomposed_text_one_character_at_a_time() {
        let text = "AéB";

        assert_eq!(at(text, 0).next_character().at(), 1);
        assert_eq!(at(text, 1).next_character().at(), 3);
        assert_eq!(at(text, 3).previous_character().at(), 1);
        assert_eq!(at(text, text.len()).previous_character().at(), 3);
        assert_eq!(at(text, 0).previous_character().at(), 0);
        assert_eq!(at(text, text.len() + 10).at(), text.len());
    }

    #[test]
    fn a_control_byte_is_a_character_of_its_own() {
        let text = "A\n\u{301}\tB";

        assert_eq!(at(text, 0).next_character().at(), 1);
        assert_eq!(at(text, 1).next_character().at(), 2);
        assert_eq!(
            at(text, 2).next_character().at(),
            4,
            "a combining mark after a newline joins nothing, so it stands alone"
        );
        assert_eq!(at(text, 4).next_character().at(), 5);
        assert_eq!(at(text, 5).previous_character().at(), 4);
        assert_eq!(at(text, 4).previous_character().at(), 2);
        assert_eq!(at(text, 2).previous_character().at(), 1);
    }

    #[test]
    fn word_motion_moves_over_whole_characters() {
        let text = "alpha beta gamma";

        assert_eq!(at(text, text.len()).previous_word().at(), 11);
        assert_eq!(at(text, 11).previous_word().at(), 6);
        assert_eq!(at(text, 0).next_word().at(), 5);
        assert_eq!(at(text, 5).next_word().at(), 10);
        assert_eq!(at(text, 11).next_word().at(), text.len());

        let unicode = "one e\u{301}lan 🇺🇸 flag";
        let flag = find(unicode, "🇺🇸");
        assert_eq!(
            at(unicode, "one e\u{301}lan".len()).next_word().at(),
            flag + "🇺🇸".len(),
            "a flag is a word character, and the whole flag is one character"
        );
        assert_eq!(at(unicode, flag).previous_word().at(), 4);
    }

    #[test]
    fn deleting_a_word_forward_takes_the_separators_after_it() {
        let text = "alpha  beta gamma";

        assert_eq!(at(text, 0).word_deletion_end().at(), 7);
        assert_eq!(at(text, 5).word_deletion_end().at(), 7);
        assert_eq!(at(text, 7).word_deletion_end().at(), 12);
        assert_eq!(at(text, 12).word_deletion_end().at(), text.len());
        assert_eq!(at("alpha, beta", 0).word_deletion_end().at(), 7);
        assert_eq!(
            at("élan 🙂 next", 0).word_deletion_end().at(),
            "élan ".len(),
            "the separators stop at the emoji, which counts as a word character"
        );
    }

    #[test]
    fn a_line_is_bounded_by_its_newlines() {
        let text = "alpha\nbeta\ngamma";

        assert_eq!(at(text, 5).line_start().at(), 0);
        assert_eq!(at(text, 8).line_start().at(), 6);
        assert_eq!(at(text, 6).line_end().at(), 10);
        assert_eq!(at(text, text.len() + 10).line_end().at(), text.len());
    }

    #[test]
    fn paragraph_motion_crosses_blank_line_delimited_blocks() {
        let text = "alpha\nbeta\n \t\ngamma\ndelta\n\nlast";
        let gamma = find(text, "gamma");
        let last = find(text, "last");

        assert_eq!(at(text, "alpha\nbeta".len()).previous_paragraph().at(), 0);
        assert_eq!(at(text, gamma).previous_paragraph().at(), 0);
        assert_eq!(at(text, 0).next_paragraph().at(), gamma);
        assert_eq!(at(text, gamma).next_paragraph().at(), last);
        assert_eq!(at(text, last).next_paragraph().at(), text.len());
    }

    #[test]
    fn a_token_never_reaches_past_the_start_of_its_line() {
        let text = "alpha\n  beta gamma";

        assert_eq!(at(text, text.len()).previous_token_in_line().at(), 13);
        assert_eq!(at(text, 13).previous_token_in_line().at(), 8);
        assert_eq!(
            at(text, 8).previous_token_in_line().at(),
            6,
            "the indentation is whitespace, and the line start is where it stops"
        );
        assert_eq!(
            at("one\te\u{301}lan", "one\te\u{301}lan".len())
                .previous_token_in_line()
                .at(),
            4
        );
    }

    #[test]
    fn a_token_and_a_word_disagree_about_punctuation() {
        let text = "cd src/core/main.rs";

        assert_eq!(at(text, text.len()).previous_word().at(), find(text, "rs"));
        assert_eq!(
            at(text, text.len()).previous_token_in_line().at(),
            find(text, "src"),
            "a path is one thing to delete, not one thing per slash"
        );
    }

    #[test]
    fn every_step_forward_lands_where_a_step_back_returns_from() {
        for text in ["", "ascii", "e\u{301}", "🇺🇸", "👍🏽", "👨‍👩‍👧‍👦", "\u{301}\u{302}x"] {
            let mut cursor = at(text, 0);
            while !cursor.is_at_end() {
                let next = cursor.next_character();
                assert!(next.at() > cursor.at(), "{text:?} made no progress");
                assert!(next.at() <= text.len());
                assert_eq!(next.previous_character().at(), cursor.at(), "{text:?}");
                cursor = next;
            }
            assert_eq!(cursor.at(), text.len());
        }
    }

    #[test]
    fn an_offset_inside_a_character_sits_at_its_start() {
        let text = "aé";

        assert_eq!(at(text, 2).at(), 1);
        assert_eq!(at(text, 1).before(), "a");
        assert_eq!(at(text, 1).after(), "é");
    }

    #[test]
    fn a_word_character_is_anything_a_name_can_hold() {
        for scalar in ['_', 'a', 'Z', '4', 'é', '書', '🙂'] {
            assert!(
                is_word_character(scalar),
                "{scalar} is past Latin-1, and everything past Latin-1 counts"
            );
        }
        for scalar in [' ', '-', '/', '.', '\n', '\u{a0}'] {
            assert!(!is_word_character(scalar), "{scalar:?}");
        }
    }
}
