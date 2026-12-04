//! Taking a character or a word back out of the composer.
//!
//! Two rules run through all four directions. A placeholder is one thing, so
//! reaching into one takes all of it rather than leaving half a `[Image #7]`
//! behind. And what one character is comes from what the terminal draws as one
//! glyph, not from what one code point is, so a backspace after an accented
//! letter takes the letter and its accent together.

use trogonai_harness_host::Tracer;
use trogonai_harness_text::{TextCursor, is_word_character};
use trogonai_harness_types::Span;

use crate::editor::{Editor, PickerPolicy};
use crate::entities::RegisteredEntities;
use crate::replacement::ImageBlocks;

/// How far one press of a delete key reaches, and in which direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeletionKind {
    /// Backspace: the character before the cursor.
    CharacterLeft,
    /// Delete: the character after the cursor.
    CharacterRight,
    /// The word before the cursor, and the run of separators it sits after.
    WordLeft,
    /// The word after the cursor, and the run of separators it sits before.
    WordRight,
}

impl Editor {
    /// Takes out what one press of a delete key reaches.
    ///
    /// A selection wins: while something is selected, every delete key takes
    /// the selection and nothing else, whichever direction it names.
    pub fn delete(
        &mut self,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        kind: DeletionKind,
        policy: PickerPolicy,
    ) -> bool {
        let mut images = images;
        self.vertical.reset();

        if self.delete_selection(tracer, images.as_deref_mut()) {
            self.apply_picker_policy(policy);
            self.reconcile_picker_after_edit();
            return true;
        }

        let Some(range) = deletion_range(self.composer.text(), self.composer.cursor(), &self.entities, kind) else {
            return false;
        };
        self.apply_picker_policy(policy);
        if !self.delete_range(tracer, images, range, range.start()) {
            return false;
        }
        self.reconcile_picker_after_edit();
        true
    }
}

/// What `kind` reaches over from `cursor`, or `None` if there is nothing there.
fn deletion_range(text: &str, cursor: usize, entities: &RegisteredEntities, kind: DeletionKind) -> Option<Span> {
    match kind {
        DeletionKind::CharacterLeft => character_left(text, cursor, entities),
        DeletionKind::CharacterRight => character_right(text, cursor, entities),
        DeletionKind::WordLeft => word_left(text, cursor, entities),
        DeletionKind::WordRight => word_right(text, cursor, entities),
    }
}

fn character_left(text: &str, cursor: usize, entities: &RegisteredEntities) -> Option<Span> {
    if cursor == 0 {
        return None;
    }
    if let Some(entity) = entities.entity_ending_at_or_containing(text, cursor) {
        return Some(entity.span());
    }
    Span::new(TextCursor::new(text, cursor).previous_character().at(), cursor)
}

fn character_right(text: &str, cursor: usize, entities: &RegisteredEntities) -> Option<Span> {
    if cursor >= text.len() {
        return None;
    }
    if let Some(entity) = entities.entity_starting_at_or_containing(text, cursor) {
        return Span::new(
            entity.span().start(),
            entities.atomic_forward_delete_end(text, cursor, entity),
        );
    }
    Span::new(cursor, TextCursor::new(text, cursor).next_character().at())
}

fn word_left(text: &str, cursor: usize, entities: &RegisteredEntities) -> Option<Span> {
    if cursor == 0 {
        return None;
    }
    if let Some(entity) = entities.entity_ending_at_or_containing(text, cursor) {
        return Some(entity.span());
    }

    let mut start = TextCursor::new(text, cursor);
    while !start.is_at_start() {
        if let Some(entity) = entities.entity_ending_at(text, start.at()) {
            start = TextCursor::new(text, entity.span().start());
            break;
        }
        let previous = start.previous_character();
        if starts_word_character(text, previous.at()) {
            break;
        }
        start = previous;
    }
    while !start.is_at_start() {
        if let Some(entity) = entities.entity_ending_at(text, start.at()) {
            start = TextCursor::new(text, entity.span().start());
            break;
        }
        let previous = start.previous_character();
        if !starts_word_character(text, previous.at()) {
            break;
        }
        start = previous;
    }
    if start.at() == cursor {
        return None;
    }
    Span::new(start.at(), cursor)
}

fn word_right(text: &str, cursor: usize, entities: &RegisteredEntities) -> Option<Span> {
    if cursor >= text.len() {
        return None;
    }
    if let Some(entity) = entities.entity_starting_at_or_containing(text, cursor) {
        return Span::new(
            entity.span().start(),
            entities.atomic_forward_delete_end(text, cursor, entity),
        );
    }

    let mut end = TextCursor::new(text, cursor);
    while !end.is_at_end() && starts_word_character(text, end.at()) {
        end = end.next_character();
    }
    while !end.is_at_end() {
        if entities.entity_starting_at(text, end.at()).is_some() {
            break;
        }
        if starts_word_character(text, end.at()) {
            break;
        }
        end = end.next_character();
    }
    if end.at() == cursor {
        return None;
    }
    Span::new(cursor, end.at())
}

pub(crate) fn starts_word_character(text: &str, at: usize) -> bool {
    text.get(at..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(is_word_character)
}

#[cfg(test)]
mod tests;
