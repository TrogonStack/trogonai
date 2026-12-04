//! Writing over a stretch of the composer with something else.
//!
//! Letting go of a placeholder is the part that cannot be skipped. A
//! placeholder is only the visible half of an entity; the other half is the
//! paste, image, or skill it stands for. Taking the text out without taking
//! the backing out leaves the composer holding something nothing spells any
//! more, so the two go together here.

use trogonai_harness_host::Tracer;
use trogonai_harness_types::{ImageId, Span, chat::ImageAttachment};

use crate::editor::{Editor, PickerPolicy};
use crate::history::{CursorSpan, Edit};

/// The images the composer's placeholders stand for.
///
/// The composer does not own these: the turn being written does, and it hands
/// them over for the length of an edit so a removed placeholder can take its
/// image with it.
pub type ImageBlocks = Vec<ImageAttachment>;

/// What a bounded write did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WriteOutcome {
    /// The text went in.
    Written,
    /// There was nothing to write over, so nothing happened.
    NothingToReplace,
    /// The message would have gone over its ceiling, so nothing happened.
    OverLimit,
}

/// Where the cursor ends up, or `None` if the range is not one the text admits.
///
/// A range the text does not admit is one that runs past the end or splits a
/// character. Both are the same answer: there is nothing here to write over.
fn planned_cursor(text: &str, range: Span, replacement_len: usize, requested_cursor_after: usize) -> Option<usize> {
    text.get(range.start()..range.end())?;
    let next_len = text.len().saturating_sub(range.len()).saturating_add(replacement_len);
    Some(requested_cursor_after.min(next_len))
}

/// Drops the attachment `id` names, if the caller is holding one under it.
pub(crate) fn forget_image(images: &mut ImageBlocks, id: ImageId) {
    if let Some(at) = images.iter().position(|image| image.id == id.get()) {
        images.remove(at);
    }
}

impl Editor {
    /// How much more the message can hold, counting what is selected as free.
    ///
    /// Zero when the message cannot be measured at all, which is the same
    /// answer as full: nothing more can be accepted either way.
    #[must_use]
    pub fn available_bytes_within(&self, ceiling: usize) -> usize {
        let Some(current) = self.expanded_len() else {
            return 0;
        };
        let selected = match self.composer.selection() {
            Some(selection) => {
                let Some(range) = Span::new(selection.start(), selection.end()) else {
                    return 0;
                };
                let Some(len) = self.entities.pastes().expanded_range_len(self.composer.text(), range) else {
                    return 0;
                };
                len
            }
            None => 0,
        };
        ceiling.saturating_sub(current.saturating_sub(selected))
    }

    /// Whether `inserted` bytes fit, over the selection if there is one.
    #[must_use]
    pub fn can_replace_selection_or_insert(&self, inserted: usize, ceiling: usize) -> bool {
        match self.composer.selection() {
            Some(selection) => match Span::new(selection.start(), selection.end()) {
                Some(range) => self.can_replace_range(range, inserted, ceiling),
                None => false,
            },
            None => self.can_insert(inserted, ceiling),
        }
    }

    /// Writes `text` over the selection, or types it where the cursor is.
    pub fn replace_selection_or_insert_within(
        &mut self,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        text: &str,
        ceiling: usize,
        policy: PickerPolicy,
    ) -> WriteOutcome {
        if self.composer.selection().is_none() {
            return if self.insert_within(tracer, text, ceiling, policy) {
                WriteOutcome::Written
            } else {
                WriteOutcome::OverLimit
            };
        }

        let outcome = self.replace_selection_within(tracer, images, text, ceiling);
        if outcome == WriteOutcome::Written && policy == PickerPolicy::Clear {
            self.pickers.clear_model_picker_flow();
        }
        outcome
    }

    /// Writes `replacement` over `range`, leaving the cursor at `cursor_after`.
    ///
    /// The cursor is clamped to the text that is left, so a caller may aim it
    /// past the end without having to measure the result first.
    pub fn replace_range_within(
        &mut self,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        range: Span,
        replacement: &str,
        cursor_after: usize,
        ceiling: usize,
    ) -> WriteOutcome {
        let Some(cursor_after) = planned_cursor(self.composer.text(), range, replacement.len(), cursor_after) else {
            return WriteOutcome::NothingToReplace;
        };
        if !self.can_replace_range(range, replacement.len(), ceiling) {
            return WriteOutcome::OverLimit;
        }

        let recorded = self.prepare_history(range, replacement, cursor_after);
        self.apply_replacement(tracer, images, range, replacement, cursor_after);
        match recorded {
            Some(edit) => self.history.record(edit),
            None => self.history.clear(),
        }
        WriteOutcome::Written
    }

    /// Writes `replacement` over what is selected, and drops the selection.
    pub fn replace_selection_within(
        &mut self,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        replacement: &str,
        ceiling: usize,
    ) -> WriteOutcome {
        let Some(selection) = self.composer.selection() else {
            return WriteOutcome::NothingToReplace;
        };
        let Some(range) = Span::new(selection.start(), selection.end()) else {
            return WriteOutcome::NothingToReplace;
        };
        let outcome = self.replace_range_within(
            tracer,
            images,
            range,
            replacement,
            range.start().saturating_add(replacement.len()),
            ceiling,
        );
        if outcome == WriteOutcome::Written {
            self.composer.clear_selection();
        }
        outcome
    }

    /// Takes out what is selected, leaving the cursor where it began.
    pub fn delete_selection(&mut self, tracer: &Tracer, images: Option<&mut ImageBlocks>) -> bool {
        let Some(selection) = self.composer.selection() else {
            return false;
        };
        let Some(range) = Span::new(selection.start(), selection.end()) else {
            return false;
        };
        if !self.can_replace_range(range, 0, self.composer.len()) {
            return false;
        }
        if !self.delete_range(tracer, images, range, range.start()) {
            return false;
        }
        self.composer.clear_selection();
        true
    }

    /// Takes out `range`, leaving the cursor at `cursor_after`.
    pub fn delete_range(
        &mut self,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        range: Span,
        cursor_after: usize,
    ) -> bool {
        let Some(cursor_after) = planned_cursor(self.composer.text(), range, 0, cursor_after) else {
            return false;
        };

        let recorded = self.prepare_history(range, "", cursor_after);
        self.apply_replacement(tracer, images, range, "", cursor_after);
        match recorded {
            Some(edit) => self.history.record(edit),
            None => self.history.clear(),
        }
        true
    }

    /// The entry this edit leaves behind, or `None` where undo cannot go.
    ///
    /// An edit that touches a placeholder is a boundary. What the placeholder
    /// stands for is about to be let go of, and putting the text back would
    /// not bring it back, so the history stops here rather than offering a
    /// step that would lie.
    pub(crate) fn prepare_history(&self, range: Span, replacement: &str, cursor_after: usize) -> Option<Edit> {
        let text = self.composer.text();
        let structured = self.entities.entity_overlapping(range).is_some()
            || (range.is_empty() && self.entities.entity_containing(text, range.start()).is_some());
        if structured {
            return None;
        }
        let removed = text.get(range.start()..range.end())?;
        Some(Edit::new(
            range.start(),
            removed,
            replacement,
            CursorSpan::new(self.composer.cursor(), cursor_after),
        ))
    }

    fn apply_replacement(
        &mut self,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        range: Span,
        replacement: &str,
        cursor_after: usize,
    ) {
        self.remove_registered_entities_overlapping(tracer, images, range);
        self.delete_input_range(tracer, range);
        self.composer.set_cursor(range.start());
        self.insert_without_recording(tracer, replacement);
        self.composer.set_cursor(cursor_after);
        self.rejection.clear();
    }

    pub(crate) fn delete_input_range(&mut self, tracer: &Tracer, range: Span) {
        if range.is_empty() {
            return;
        }
        self.entities.discard_pending_auto_separator();
        self.entities.adjust_for_delete(tracer, range);
        let removed = self.composer.delete_range(range.start(), range.end());
        debug_assert!(removed, "the plan checked the range is text that is there");
    }

    pub(crate) fn remove_registered_entities_overlapping(
        &mut self,
        tracer: &Tracer,
        images: Option<&mut ImageBlocks>,
        range: Span,
    ) {
        let mut images = images;
        while let Some(entity) = self.entities.entity_overlapping(range) {
            if let Some(id) = self.entities.remove(tracer, entity)
                && let Some(images) = images.as_deref_mut()
            {
                forget_image(images, id);
            }
        }
    }
}

#[cfg(test)]
mod tests;
