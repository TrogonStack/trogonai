//! Everything one keystroke into the composer touches, and the order it moves.

use trogonai_harness_host::Tracer;
use trogonai_harness_text::{Composer, fits_replacing, fits_within};
use trogonai_harness_types::Span;

use crate::entities::RegisteredEntities;
use crate::history::{CursorSpan, Edit, EditHistory};
use crate::picker::Pickers;
use crate::rejection::RejectionNotice;
use crate::vertical::VerticalNavigation;

/// What an insertion does to an open model picker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerPolicy {
    /// Leave the flow alone, because the keystroke is part of driving it.
    Preserve,
    /// Close the flow, because the person went back to writing a message.
    Clear,
}

/// A composer field and everything an edit to it moves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Editor {
    pub(crate) composer: Composer,
    pub(crate) history: EditHistory,
    pub(crate) pickers: Pickers,
    pub(crate) entities: RegisteredEntities,
    pub(crate) vertical: VerticalNavigation,
    pub(crate) rejection: RejectionNotice,
}

impl Editor {
    /// An empty field, with nothing typed, embedded, remembered or open.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The text and the cursor.
    #[must_use]
    pub const fn composer(&self) -> &Composer {
        &self.composer
    }

    /// The text and the cursor, to move directly.
    pub const fn composer_mut(&mut self) -> &mut Composer {
        &mut self.composer
    }

    /// What can be walked back.
    #[must_use]
    pub const fn history(&self) -> &EditHistory {
        &self.history
    }

    /// What can be walked back, to drive directly.
    pub const fn history_mut(&mut self) -> &mut EditHistory {
        &mut self.history
    }

    /// Where every picker is.
    #[must_use]
    pub const fn pickers(&self) -> &Pickers {
        &self.pickers
    }

    /// Where every picker is, to drive directly.
    pub const fn pickers_mut(&mut self) -> &mut Pickers {
        &mut self.pickers
    }

    /// What the text has embedded in it.
    #[must_use]
    pub const fn entities(&self) -> &RegisteredEntities {
        &self.entities
    }

    /// What the text has embedded in it, to register into directly.
    pub const fn entities_mut(&mut self) -> &mut RegisteredEntities {
        &mut self.entities
    }

    /// The column a run of up and down presses is aiming at.
    #[must_use]
    pub const fn vertical(&self) -> &VerticalNavigation {
        &self.vertical
    }

    /// The column a run of up and down presses is aiming at, to drive directly.
    pub const fn vertical_mut(&mut self) -> &mut VerticalNavigation {
        &mut self.vertical
    }

    /// Whether the field last refused something for being too long.
    #[must_use]
    pub const fn rejection(&self) -> &RejectionNotice {
        &self.rejection
    }

    /// Whether the field last refused something, to drive directly.
    pub const fn rejection_mut(&mut self) -> &mut RejectionNotice {
        &mut self.rejection
    }

    /// How long the message would be with every placeholder written out.
    ///
    /// [`None`] when a placeholder in the text has no paste behind it, which
    /// means the length cannot be known and no limit can be checked against it.
    #[must_use]
    pub fn expanded_len(&self) -> Option<usize> {
        self.entities.pastes().expanded_len(self.composer.text())
    }

    /// Whether `inserted` more bytes fit under `ceiling`.
    #[must_use]
    pub fn can_insert(&self, inserted: usize, ceiling: usize) -> bool {
        self.expanded_len()
            .is_some_and(|current| fits_within(current, inserted, ceiling))
    }

    /// Whether writing `inserted` bytes over `replaced` fits under `ceiling`.
    #[must_use]
    pub fn can_replace_range(&self, replaced: Span, inserted: usize, ceiling: usize) -> bool {
        let text = self.composer.text();
        let Some(current) = self.entities.pastes().expanded_len(text) else {
            return false;
        };
        self.entities
            .pastes()
            .expanded_range_len(text, replaced)
            .is_some_and(|removed| fits_replacing(current, removed, inserted, ceiling))
    }

    /// Types one character in, unless the message would go over `ceiling`.
    ///
    /// Answers whether it went in.
    pub fn insert_character_within(
        &mut self,
        tracer: &Tracer,
        scalar: char,
        ceiling: usize,
        policy: PickerPolicy,
    ) -> bool {
        let mut encoded = [0_u8; 4];
        self.insert_within(tracer, scalar.encode_utf8(&mut encoded), ceiling, policy)
    }

    /// Types text in at the cursor.
    ///
    /// A single character where a completion already typed a space of its own
    /// settles that debt instead of writing anything, so the person pressing
    /// space after a completion does not end up with two.
    pub fn insert(&mut self, tracer: &Tracer, text: &str, policy: PickerPolicy) {
        if text.is_empty() {
            return;
        }
        if let Some(scalar) = only_character(text)
            && self.claim_pending_auto_separator(scalar, policy)
        {
            return;
        }

        let start = self.composer.cursor();
        let inside_entity = self.entities.entity_containing(self.composer.text(), start);
        let recorded = inside_entity.is_none().then(|| {
            Edit::new(
                start,
                "",
                text,
                CursorSpan::new(start, start.saturating_add(text.len())),
            )
        });

        self.entities.discard_pending_auto_separator();
        self.vertical.reset();
        self.apply_picker_policy(policy);
        self.entities.convert_skill_token_containing(start);
        self.composer.insert(text);
        self.entities.shift_for_insert(tracer, start, text.len());
        self.reconcile_picker_after_edit();

        match recorded {
            Some(edit) => self.history.record(edit),
            None => self.history.clear(),
        }
    }

    /// Types text in, unless the message would go over `ceiling`.
    ///
    /// All of it or none of it, and nothing else moves either: a refused
    /// keystroke leaves the picker, the history and the aimed-at column exactly
    /// where they were, because nothing happened.
    pub fn insert_within(&mut self, tracer: &Tracer, text: &str, ceiling: usize, policy: PickerPolicy) -> bool {
        if !self.can_insert(text.len(), ceiling) {
            if let Some(scalar) = only_character(text) {
                let owed = self.entities.pending_auto_separator();
                if self.claim_pending_auto_separator(scalar, policy) {
                    self.rejection.clear();
                    return true;
                }
                self.entities.restore_pending_auto_separator(owed);
            }
            return false;
        }

        self.insert(tracer, text, policy);
        self.rejection.clear();
        true
    }

    /// Types text in without remembering it, for a caller keeping its own record.
    ///
    /// What it is actually for is a caller in the middle of its own transaction, which will
    /// write one history entry covering the whole thing and must not have this write land in
    /// the middle of it. The aimed-at column and the picker flow are left alone for the same
    /// reason.
    pub fn insert_without_recording(&mut self, tracer: &Tracer, text: &str) {
        if text.is_empty() {
            return;
        }

        self.entities.discard_pending_auto_separator();
        let start = self.composer.cursor();
        self.entities.convert_skill_token_containing(start);
        self.composer.insert(text);
        self.entities.shift_for_insert(tracer, start, text.len());
        self.reconcile_picker_after_edit();
    }

    /// Settles a separator a completion already typed, if this keystroke is it.
    fn claim_pending_auto_separator(&mut self, scalar: char, policy: PickerPolicy) -> bool {
        if !self
            .entities
            .claim_pending_auto_separator(self.composer.text(), self.composer.cursor(), scalar)
        {
            return false;
        }

        self.vertical.reset();
        self.apply_picker_policy(policy);
        self.reconcile_picker_after_edit();
        true
    }

    pub(crate) fn apply_picker_policy(&mut self, policy: PickerPolicy) {
        match policy {
            PickerPolicy::Preserve => {}
            PickerPolicy::Clear => self.pickers.clear_model_picker_flow(),
        }
    }

    pub(crate) fn reconcile_picker_after_edit(&mut self) {
        self.pickers.reconcile_inline_picker_after_edit(&self.composer);
        self.pickers.reset_active_completion_index();
    }
}

/// The one character `text` is, when it is exactly one.
fn only_character(text: &str) -> Option<char> {
    let mut scalars = text.chars();
    let first = scalars.next()?;
    scalars.next().is_none().then_some(first)
}

#[cfg(test)]
mod tests;
