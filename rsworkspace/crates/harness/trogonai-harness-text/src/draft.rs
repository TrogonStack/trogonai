//! Text somebody is typing, and the cursor they are typing it at.
//!
//! [`Draft`] is the pair itself. A cursor that cannot be separated from its text
//! is a cursor that cannot be left pointing into the wrong buffer, and the byte
//! ceiling belongs to the caller that knows what the text is for rather than to
//! the buffer.

use crate::cursor::TextCursor;

/// Where a cursor goes when somebody presses a key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CursorMove {
    /// One character back.
    Left,
    /// One character on.
    Right,
    /// The very start of the text, not of the line.
    Start,
    /// The very end of the text, not of the line.
    End,
    /// The start of the word before the cursor.
    WordLeft,
    /// The end of the word after the cursor.
    WordRight,
}

/// What became of text somebody tried to type into a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum InsertOutcome {
    /// All of it went in.
    Inserted,
    /// Nothing is being typed, so there was nowhere to put it.
    Inactive,
    /// The draft is as long as it may get, and none of it went in.
    LimitExceeded,
}

/// How much text a keystroke removes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Deletion {
    /// The character before the cursor.
    Backward,
    /// The character the cursor is on.
    Forward,
    /// Back to the start of the word before the cursor.
    WordLeft,
    /// Back to the start of the whitespace-separated token, within the line.
    TokenLeft,
    /// On through the word after the cursor and the separators behind it.
    WordRight,
    /// Back to the start of the line.
    ToLineStart,
    /// On to the end of the line, taking the newline when already there.
    ToLineEnd,
}

/// Text being typed, together with the cursor it is being typed at.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Draft {
    text: String,
    cursor: usize,
}

impl Draft {
    /// An empty draft.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What has been typed.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// Where the cursor sits, as a byte offset.
    #[must_use]
    pub const fn cursor(&self) -> usize {
        self.cursor
    }

    /// How many bytes have been typed.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.text.len()
    }

    /// Whether nothing has been typed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Throws the text away and puts the cursor back at the start.
    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    fn at(&self) -> TextCursor<'_> {
        TextCursor::new(&self.text, self.cursor)
    }

    /// Types text in at the cursor.
    pub fn insert(&mut self, text: &str) {
        self.text.insert_str(self.cursor, text);
        self.cursor += text.len();
    }

    /// Types text in at the cursor, unless the result would be too long.
    ///
    /// All of it or none of it: a limit that truncated would leave a person
    /// looking at a draft they did not type, and half a pasted path is a
    /// different path.
    pub fn insert_within(&mut self, text: &str, ceiling: usize) -> bool {
        if !fits_within(self.text.len(), text.len(), ceiling) {
            return false;
        }
        self.insert(text);
        true
    }

    /// Moves the cursor, and answers whether it went anywhere.
    pub fn move_cursor(&mut self, motion: CursorMove) -> bool {
        let at = self.at();
        let next = match motion {
            CursorMove::Left => at.previous_character().at(),
            CursorMove::Right => at.next_character().at(),
            CursorMove::Start => 0,
            CursorMove::End => self.text.len(),
            CursorMove::WordLeft => at.previous_word().at(),
            CursorMove::WordRight => at.next_word().at(),
        };
        let moved = next != self.cursor;
        self.cursor = next;
        moved
    }

    /// Removes text around the cursor, and answers whether anything went.
    pub fn delete(&mut self, deletion: Deletion) -> bool {
        let at = self.at();
        let (start, end) = match deletion {
            Deletion::Backward => (at.previous_character().at(), self.cursor),
            Deletion::Forward => (self.cursor, at.next_character().at()),
            Deletion::WordLeft => (at.previous_word().at(), self.cursor),
            Deletion::TokenLeft => (at.previous_token_in_line().at(), self.cursor),
            Deletion::WordRight => (self.cursor, at.word_deletion_end().at()),
            Deletion::ToLineStart => (at.line_start().at(), self.cursor),
            Deletion::ToLineEnd => {
                let line_end = at.line_end().at();
                let end = if self.cursor == line_end && line_end < self.text.len() {
                    line_end + 1
                } else {
                    line_end
                };
                (self.cursor, end)
            }
        };
        self.delete_range(start, end)
    }

    /// Removes `text[start..end]` and leaves the cursor where the text it was
    /// on went.
    pub(crate) fn delete_range(&mut self, start: usize, end: usize) -> bool {
        self.replace_range(start, end, "")
    }

    /// Swaps `text[start..end]` for `replacement`, and answers whether the text
    /// changed.
    ///
    /// The cursor follows the text it was on: after the replacement if it was
    /// after what went, at the end of the replacement if it was inside it.
    /// Offsets are clamped to the text and snapped into the character they land
    /// in, so a caller measuring a position in display columns cannot cut a
    /// scalar in half.
    pub(crate) fn replace_range(&mut self, start: usize, end: usize, replacement: &str) -> bool {
        let start = TextCursor::new(&self.text, start).at();
        let end = TextCursor::new(&self.text, end.max(start)).at();
        if start == end && replacement.is_empty() {
            return false;
        }
        self.text.replace_range(start..end, replacement);
        if self.cursor >= end {
            self.cursor = self.cursor - (end - start) + replacement.len();
        } else if self.cursor > start {
            self.cursor = start + replacement.len();
        }
        true
    }

    /// Moves the cursor to a byte offset, clamped to the text and snapped into
    /// the character it lands in.
    pub fn set_cursor(&mut self, at: usize) {
        self.cursor = TextCursor::new(&self.text, at).at();
    }

    /// Exchanges the text with `other`, and puts the cursor at the end of what
    /// arrived.
    pub(crate) fn swap_text(&mut self, other: &mut String) {
        core::mem::swap(&mut self.text, other);
        self.cursor = self.text.len();
    }
}

/// Whether `inserted` more bytes fit beside `current` under `ceiling`.
///
/// A current length already past the ceiling admits nothing rather than wrapping the
/// subtraction.
#[must_use]
pub const fn fits_within(current: usize, inserted: usize, ceiling: usize) -> bool {
    current <= ceiling && inserted <= ceiling - current
}

/// Whether replacing `replaced` of `current` bytes with `inserted` fits under
/// `ceiling`.
///
/// Here that is answered rather than asserted: the two lengths reach this from different
/// measurements of the same field, and a paste is not worth a panic.
#[must_use]
pub const fn fits_replacing(current: usize, replaced: usize, inserted: usize, ceiling: usize) -> bool {
    replaced <= current && fits_within(current - replaced, inserted, ceiling)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str) -> Draft {
        let mut draft = Draft::new();
        draft.insert(text);
        draft
    }

    #[test]
    fn typing_leaves_the_cursor_after_what_was_typed() {
        let mut draft = typed("ac");
        draft.move_cursor(CursorMove::Left);
        draft.insert("b");

        assert_eq!(draft.text(), "abc");
        assert_eq!(draft.cursor(), 2);
        assert_eq!(draft.len(), 3);
        assert!(!draft.is_empty());
    }

    #[test]
    fn a_draft_at_its_ceiling_takes_all_of_an_insert_or_none_of_it() {
        let mut draft = Draft::new();

        assert!(draft.insert_within("ab", 3));
        assert!(!draft.insert_within("cd", 3));
        assert_eq!(draft.text(), "ab", "half of an insert is not an insert");
        assert!(draft.insert_within("c", 3));
        assert_eq!(draft.text(), "abc");
        assert!(draft.insert_within("", 3), "nothing always fits");
    }

    #[test]
    fn a_ceiling_below_what_is_already_typed_refuses_everything() {
        let mut draft = typed("abcd");

        assert!(!draft.insert_within("e", 2));
        assert_eq!(draft.text(), "abcd");
    }

    #[test]
    fn the_cursor_moves_over_whole_characters_and_stops_at_the_ends() {
        let mut draft = typed("Ae\u{301}B");

        assert!(!draft.move_cursor(CursorMove::End));
        assert!(draft.move_cursor(CursorMove::Left));
        assert_eq!(draft.cursor(), 4);
        assert!(draft.move_cursor(CursorMove::Left));
        assert_eq!(draft.cursor(), 1);
        assert!(draft.move_cursor(CursorMove::Start));
        assert!(
            !draft.move_cursor(CursorMove::Left),
            "there is nothing before the start to move to"
        );
        assert!(draft.move_cursor(CursorMove::Right));
        assert_eq!(draft.cursor(), 1);
    }

    #[test]
    fn word_motion_crosses_words_and_not_characters() {
        let mut draft = typed("alpha beta");

        assert!(draft.move_cursor(CursorMove::WordLeft));
        assert_eq!(draft.cursor(), 6);
        assert!(draft.move_cursor(CursorMove::WordLeft));
        assert_eq!(draft.cursor(), 0);
        assert!(draft.move_cursor(CursorMove::WordRight));
        assert_eq!(draft.cursor(), 5);
    }

    #[test]
    fn backspace_takes_the_whole_character_before_the_cursor() {
        let mut draft = typed("A🙂");

        assert!(draft.delete(Deletion::Backward));
        assert_eq!(draft.text(), "A");
        assert_eq!(draft.cursor(), 1);
        assert!(draft.delete(Deletion::Backward));
        assert!(draft.is_empty());
        assert!(
            !draft.delete(Deletion::Backward),
            "an empty draft has nothing left to take"
        );
    }

    #[test]
    fn deleting_forward_takes_the_character_the_cursor_is_on() {
        let mut draft = typed("a🙂b");
        draft.move_cursor(CursorMove::Start);

        assert!(draft.delete(Deletion::Forward));
        assert_eq!(draft.text(), "🙂b");
        assert!(draft.delete(Deletion::Forward));
        assert_eq!(draft.text(), "b");
        assert_eq!(draft.cursor(), 0);
    }

    #[test]
    fn deleting_a_word_left_and_a_token_left_disagree_over_punctuation() {
        let mut word = typed("cd src/core");
        assert!(word.delete(Deletion::WordLeft));
        assert_eq!(word.text(), "cd src/");

        let mut token = typed("cd src/core");
        assert!(token.delete(Deletion::TokenLeft));
        assert_eq!(token.text(), "cd ");
        assert_eq!(token.cursor(), 3);
    }

    #[test]
    fn a_token_deletion_stops_at_the_start_of_its_own_line() {
        let mut draft = typed("first\n  second");

        assert!(draft.delete(Deletion::TokenLeft));
        assert_eq!(draft.text(), "first\n  ");
        assert!(draft.delete(Deletion::TokenLeft));
        assert_eq!(draft.text(), "first\n", "the line above is not this line");
        assert!(!draft.delete(Deletion::TokenLeft));
    }

    #[test]
    fn deleting_a_word_right_takes_the_separators_after_it() {
        let mut draft = typed("one two\nthree four");
        draft.move_cursor(CursorMove::Start);

        assert!(draft.delete(Deletion::WordRight));
        assert_eq!(draft.text(), "two\nthree four");
        assert_eq!(draft.cursor(), 0);
    }

    #[test]
    fn deleting_to_the_line_start_leaves_the_lines_around_it() {
        let mut draft = typed("one\ntwo three");
        draft.move_cursor(CursorMove::WordLeft);

        assert!(draft.delete(Deletion::ToLineStart));
        assert_eq!(draft.text(), "one\nthree");
        assert_eq!(draft.cursor(), 4);
    }

    #[test]
    fn deleting_to_the_line_end_at_the_line_end_joins_the_next_line() {
        let mut draft = typed("alpha\nbeta");
        draft.move_cursor(CursorMove::Start);
        draft.move_cursor(CursorMove::WordRight);

        assert!(draft.delete(Deletion::ToLineEnd));
        assert_eq!(draft.text(), "alphabeta");
        assert_eq!(draft.cursor(), 5);
        draft.move_cursor(CursorMove::End);
        assert!(
            !draft.delete(Deletion::ToLineEnd),
            "there is no newline past the last line to take"
        );
    }

    #[test]
    fn a_deletion_spanning_the_cursor_leaves_it_where_the_text_went() {
        let mut draft = typed("one two three");
        draft.move_cursor(CursorMove::Start);
        draft.move_cursor(CursorMove::WordRight);
        draft.move_cursor(CursorMove::Right);

        assert!(draft.delete(Deletion::ToLineEnd));
        assert_eq!(draft.text(), "one ");
        assert_eq!(draft.cursor(), 4);
    }

    #[test]
    fn clearing_a_draft_puts_the_cursor_back_at_the_start() {
        let mut draft = typed("something");
        draft.clear();

        assert!(draft.is_empty());
        assert_eq!(draft.cursor(), 0);
        assert_eq!(draft, Draft::new());
    }
}

#[cfg(test)]
mod ceiling_tests {
    use super::{fits_replacing, fits_within};

    #[test]
    fn a_bounded_field_admits_what_fits_and_nothing_more() {
        assert!(fits_within(4095, 1, 4096));
        assert!(!fits_within(4095, 2, 4096));
        assert!(!fits_within(5000, 0, 4096));
        assert!(fits_replacing(4094, 8, 10, 4096));
        assert!(!fits_replacing(4094, 8, 11, 4096));
    }

    #[test]
    fn replacing_more_than_there_is_admits_nothing() {
        assert!(!fits_replacing(4, 8, 0, 4096));
    }
}
