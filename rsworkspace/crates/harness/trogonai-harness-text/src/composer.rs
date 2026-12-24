//! Text somebody is composing, and the part of it they have selected.
//!
//! Every byte offset handed in from outside is clamped to the text and snapped
//! into the character it lands in, because the offsets that reach here are
//! measured in display columns by whoever drew the text.

use core::ops::Range;

use crate::cursor::TextCursor;
use crate::draft::Draft;

/// A stretch of selected text, by byte offsets into the composer.
///
/// A selection that exists covers at least one byte: an anchor sitting on the
/// cursor is somebody who has not selected anything yet, not an empty
/// selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Selection {
    start: usize,
    end: usize,
}

impl Selection {
    /// Where the selection begins.
    #[must_use]
    pub const fn start(self) -> usize {
        self.start
    }

    /// Where the selection ends.
    #[must_use]
    pub const fn end(self) -> usize {
        self.end
    }

    /// The selection as a range, for slicing the text it came from.
    #[must_use]
    pub const fn byte_range(self) -> Range<usize> {
        self.start..self.end
    }
}

/// Which end of a selection the cursor keeps when the selection goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SelectionEdge {
    /// The earlier end, which is where a left arrow leaves the cursor.
    Start,
    /// The later end, which is where a right arrow leaves it.
    End,
}

/// Text being composed, the cursor in it, and what of it is selected.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Composer {
    draft: Draft,
    anchor: Option<usize>,
}

impl Composer {
    /// An empty composer.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// What has been composed.
    #[must_use]
    pub fn text(&self) -> &str {
        self.draft.text()
    }

    /// Where the cursor sits, as a byte offset.
    #[must_use]
    pub const fn cursor(&self) -> usize {
        self.draft.cursor()
    }

    /// How many bytes have been composed.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.draft.len()
    }

    /// Whether nothing has been composed.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.draft.is_empty()
    }

    /// Whether a selection is being made, whether or not it covers anything.
    ///
    /// It is not the same question as [`Self::selection`]: an anchor dropped where the cursor
    /// already was covers nothing yet, and dragging from there is what makes it a selection.
    #[must_use]
    pub const fn is_selecting(&self) -> bool {
        self.anchor.is_some()
    }

    /// Replaces everything with `text` and leaves the cursor after it.
    pub fn set_text(&mut self, text: &str) {
        self.draft.clear();
        self.draft.insert(text);
        self.anchor = None;
    }

    /// Throws away the text, the cursor and the selection.
    pub fn clear(&mut self) {
        self.draft.clear();
        self.anchor = None;
    }

    /// Exchanges the text with `other`, putting the cursor after what arrived.
    ///
    /// `swapInput`: how the composer recalls a draft it put aside, or hands the
    /// current one to a history entry, without copying either.
    pub fn swap_text(&mut self, other: &mut String) {
        self.draft.swap_text(other);
        self.anchor = None;
    }

    /// Drops a selection anchor at `offset`, and answers whether anything moved.
    pub fn begin_selection(&mut self, offset: usize) -> bool {
        let offset = self.offset(offset);
        let changed = self.anchor != Some(offset) || self.cursor() != offset;
        self.anchor = Some(offset);
        self.draft.set_cursor(offset);
        changed
    }

    /// Drags the loose end of the selection to `offset`.
    ///
    /// Answers whether it went anywhere, and does nothing at all when there is
    /// no anchor to drag from.
    pub fn extend_selection(&mut self, offset: usize) -> bool {
        if self.anchor.is_none() {
            return false;
        }
        let offset = self.offset(offset);
        if self.cursor() == offset {
            return false;
        }
        self.draft.set_cursor(offset);
        true
    }

    /// Ends a drag, forgetting an anchor that never left the cursor.
    pub fn finish_selection(&mut self) {
        if self.anchor == Some(self.cursor()) {
            self.anchor = None;
        }
    }

    /// Forgets the anchor, and answers whether there was one.
    pub fn clear_selection(&mut self) -> bool {
        self.anchor.take().is_some()
    }

    /// What is selected, if anything is.
    #[must_use]
    pub fn selection(&self) -> Option<Selection> {
        let anchor = self.anchor?;
        let cursor = self.cursor();
        if anchor == cursor {
            return None;
        }
        Some(Selection {
            start: anchor.min(cursor),
            end: anchor.max(cursor),
        })
    }

    /// The selected text, if any is.
    #[must_use]
    pub fn selected_text(&self) -> Option<&str> {
        Some(&self.text()[self.selection()?.byte_range()])
    }

    /// Forgets the selection, and answers how many bytes it covered.
    ///
    /// `None` when nothing was selected, which is what tells a caller that a
    /// paste replaces nothing rather than an empty stretch.
    pub fn discard_selection(&mut self) -> Option<usize> {
        let dropped = self.selection().map(|selection| selection.byte_range().len());
        self.anchor = None;
        dropped
    }

    /// Leaves the cursor at one end of the selection and forgets the rest.
    ///
    /// Answers whether there was a selection to collapse. An anchor that covers
    /// nothing is still forgotten, so a drag that never moved does not keep the
    /// next arrow key from moving the cursor.
    pub fn collapse_selection(&mut self, edge: SelectionEdge) -> bool {
        let Some(selection) = self.selection() else {
            self.anchor = None;
            return false;
        };
        self.draft.set_cursor(match edge {
            SelectionEdge::Start => selection.start(),
            SelectionEdge::End => selection.end(),
        });
        self.anchor = None;
        true
    }

    /// Puts the cursor at `offset` and forgets any selection.
    pub fn set_cursor(&mut self, offset: usize) -> bool {
        let offset = self.offset(offset);
        let changed = self.cursor() != offset || self.anchor.is_some();
        self.draft.set_cursor(offset);
        self.anchor = None;
        changed
    }

    /// Puts the cursor at `offset`, selecting on the way when asked to.
    ///
    /// Selecting from a cursor with no anchor anchors it where it was, which is
    /// what makes shift and an arrow key select rather than move.
    pub fn move_cursor_to(&mut self, offset: usize, extend_selection: bool) -> bool {
        if !extend_selection {
            return self.set_cursor(offset);
        }
        let offset = self.offset(offset);
        if self.anchor.is_none() {
            self.anchor = Some(self.cursor());
        }
        if self.cursor() == offset {
            return false;
        }
        self.draft.set_cursor(offset);
        true
    }

    /// Selects everything, or clears the selection when there is nothing to
    /// select.
    pub fn select_all(&mut self) -> bool {
        if self.is_empty() {
            return self.clear_selection();
        }
        let end = self.len();
        let changed = self.anchor != Some(0) || self.cursor() != end;
        self.anchor = Some(0);
        self.draft.set_cursor(end);
        changed
    }

    /// One character back, or to the near end of the selection.
    pub fn move_character_left(&mut self) -> bool {
        if self.collapse_selection(SelectionEdge::Start) {
            return true;
        }
        if self.cursor() == 0 {
            return false;
        }
        let at = self.at().previous_character().at();
        self.set_cursor(at)
    }

    /// One character on, or to the far end of the selection.
    pub fn move_character_right(&mut self) -> bool {
        if self.collapse_selection(SelectionEdge::End) {
            return true;
        }
        if self.cursor() >= self.len() {
            return false;
        }
        let at = self.at().next_character().at();
        self.set_cursor(at)
    }

    /// To the very start of the text.
    pub fn move_home(&mut self) -> bool {
        self.set_cursor(0)
    }

    /// To the start of the line the cursor is on.
    pub fn move_line_start(&mut self) -> bool {
        let at = self.at().line_start().at();
        self.set_cursor(at)
    }

    /// To the end of the line the cursor is on.
    pub fn move_line_end(&mut self) -> bool {
        let at = self.at().line_end().at();
        self.set_cursor(at)
    }

    /// Types text in at the cursor, and forgets any selection.
    pub fn insert(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        self.draft.insert(text);
        self.anchor = None;
    }

    /// Removes `text[start..end]`, and answers whether anything went.
    ///
    /// The anchor moves with the text around it rather than being forgotten, so
    /// a deletion inside a drag leaves the drag where the remaining text is.
    pub fn delete_range(&mut self, start: usize, end: usize) -> bool {
        let start = self.offset(start);
        let end = self.offset(end.max(start));
        if start == end {
            return false;
        }
        if let Some(anchor) = self.anchor {
            self.anchor = Some(offset_after_delete(anchor, start, end));
        }
        self.draft.delete_range(start, end)
    }

    /// Swaps the character before the cursor for another, when it is the one
    /// expected.
    ///
    /// `replaceByteBeforeCursor`, which is how a trailing backslash becomes the newline it was
    /// asking for.
    pub fn replace_character_before_cursor(&mut self, expected: char, replacement: char) -> bool {
        let cursor = self.cursor();
        if !self.text()[..cursor].ends_with(expected) {
            return false;
        }
        let mut encoded = [0u8; 4];
        self.draft.replace_range(
            cursor - expected.len_utf8(),
            cursor,
            replacement.encode_utf8(&mut encoded),
        );
        self.anchor = None;
        true
    }

    fn at(&self) -> TextCursor<'_> {
        TextCursor::new(self.text(), self.cursor())
    }

    fn offset(&self, raw: usize) -> usize {
        TextCursor::new(self.text(), raw).at()
    }
}

/// Where an offset ends up once `text[start..end]` is gone.
fn offset_after_delete(offset: usize, start: usize, end: usize) -> usize {
    if offset >= end {
        return offset - (end - start);
    }
    if offset > start {
        return start;
    }
    offset
}

#[cfg(test)]
mod tests;
