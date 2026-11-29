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
mod tests;

#[cfg(test)]
mod ceiling_tests;
