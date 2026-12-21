//! Moving the cursor along the text, rather than up and down it.
//!
//! Two rules run through all of it. A motion abandons whichever column a run of
//! up and down presses was aiming at, because the person is no longer walking
//! down a column. And a registered entity is one thing: the cursor lands on
//! either side of an `[Image #2]` and never inside it, so the placeholder can
//! never be half deleted by whatever comes next.

use trogonai_harness_text::{SelectionEdge, TextCursor};

use crate::action::{MoveIntent, MoveKind};
use crate::deletion::starts_word_character;
use crate::editor::Editor;
use crate::entities::RegisteredEntities;

impl Editor {
    /// Applies one motion, and answers whether anything moved.
    ///
    /// The motions that depend on how the text was drawn refuse here rather
    /// than guessing: up, down and the paged pair belong to whatever knows the
    /// width of the screen, and answering `false` is what hands them on.
    pub fn move_cursor(&mut self, intent: MoveIntent) -> bool {
        self.vertical.reset();
        let extend = intent.extends_selection();
        match intent.kind() {
            MoveKind::CharacterLeft => self.move_character_left(extend),
            MoveKind::CharacterRight => self.move_character_right(extend),
            MoveKind::WordLeft => self.move_word_left(extend),
            MoveKind::WordRight => self.move_word_right(extend),
            MoveKind::LineStart => {
                let at = self.at().line_start().at();
                self.composer.move_cursor_to(at, extend)
            }
            MoveKind::LineEnd => {
                let at = self.at().line_end().at();
                self.composer.move_cursor_to(at, extend)
            }
            MoveKind::DraftStart => self.composer.move_cursor_to(0, extend),
            MoveKind::DraftEnd => {
                let end = self.composer.len();
                self.composer.move_cursor_to(end, extend)
            }
            MoveKind::ParagraphUp => {
                let at = self.at().previous_paragraph().at();
                self.composer.move_cursor_to(at, extend)
            }
            MoveKind::ParagraphDown => {
                let at = self.at().next_paragraph().at();
                self.composer.move_cursor_to(at, extend)
            }
            MoveKind::VisualUp | MoveKind::VisualDown | MoveKind::PageUp | MoveKind::PageDown => false,
        }
    }

    fn at(&self) -> TextCursor<'_> {
        TextCursor::new(self.composer.text(), self.composer.cursor())
    }

    fn move_character_left(&mut self, extend_selection: bool) -> bool {
        if !extend_selection && self.composer.collapse_selection(SelectionEdge::Start) {
            return true;
        }
        if self.composer.cursor() == 0 {
            return false;
        }
        let at = match self
            .entities
            .entity_ending_at(self.composer.text(), self.composer.cursor())
        {
            Some(entity) => entity.span().start(),
            None => self.at().previous_character().at(),
        };
        self.composer.move_cursor_to(at, extend_selection)
    }

    fn move_character_right(&mut self, extend_selection: bool) -> bool {
        if !extend_selection && self.composer.collapse_selection(SelectionEdge::End) {
            return true;
        }
        if self.composer.cursor() >= self.composer.len() {
            return false;
        }
        let at = match self
            .entities
            .entity_starting_at(self.composer.text(), self.composer.cursor())
        {
            Some(entity) => entity.span().end(),
            None => self.at().next_character().at(),
        };
        self.composer.move_cursor_to(at, extend_selection)
    }

    fn move_word_left(&mut self, extend_selection: bool) -> bool {
        if !extend_selection && self.composer.collapse_selection(SelectionEdge::Start) {
            return true;
        }
        if self.composer.cursor() == 0 {
            return false;
        }
        let at = word_left_reach(self.composer.text(), self.composer.cursor(), &self.entities);
        self.composer.move_cursor_to(at, extend_selection)
    }

    fn move_word_right(&mut self, extend_selection: bool) -> bool {
        if !extend_selection && self.composer.collapse_selection(SelectionEdge::End) {
            return true;
        }
        if self.composer.cursor() >= self.composer.len() {
            return false;
        }
        let at = word_right_reach(self.composer.text(), self.composer.cursor(), &self.entities);
        self.composer.move_cursor_to(at, extend_selection)
    }
}

/// Where a word-left press from `cursor` lands.
///
/// The separators before the cursor first, then the word behind them, which is
/// what makes a second press step over a second word rather than stopping on
/// the space between them. An entity ends the walk wherever it is met, so a
/// press beside a placeholder lands in front of the whole placeholder.
fn word_left_reach(text: &str, cursor: usize, entities: &RegisteredEntities) -> usize {
    let mut at = cursor;
    while at > 0 {
        if let Some(entity) = entities.entity_ending_at(text, at) {
            return entity.span().start();
        }
        let previous = TextCursor::new(text, at).previous_character().at();
        if starts_word_character(text, previous) {
            break;
        }
        at = previous;
    }
    while at > 0 {
        if let Some(entity) = entities.entity_ending_at(text, at) {
            return entity.span().start();
        }
        let previous = TextCursor::new(text, at).previous_character().at();
        if !starts_word_character(text, previous) {
            break;
        }
        at = previous;
    }
    at
}

/// Where a word-right press from `cursor` lands.
///
/// A placeholder met on the way to a word is stepped over whole; one met after
/// the word has begun stops the walk in front of it instead, because the word
/// and the placeholder are two things and one press takes one of them.
fn word_right_reach(text: &str, cursor: usize, entities: &RegisteredEntities) -> usize {
    let mut at = cursor;
    while at < text.len() {
        if let Some(entity) = entities.entity_starting_at(text, at) {
            return entity.span().end();
        }
        if starts_word_character(text, at) {
            break;
        }
        at = TextCursor::new(text, at).next_character().at();
    }
    while at < text.len() {
        if entities.entity_starting_at(text, at).is_some() || !starts_word_character(text, at) {
            break;
        }
        at = TextCursor::new(text, at).next_character().at();
    }
    at
}

#[cfg(test)]
mod tests;
