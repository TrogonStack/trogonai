//! Walking one recorded edit back, and walking it forward again.
//!
//! So every transition is checked in full before anything is written, and an
//! entry that does not describe the text any more takes the whole history down
//! with it. A history that cannot be walked back must not look walkable.

use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_types::Span;

use crate::constants::TRACE_SCOPE;
use crate::editor::Editor;
use crate::entities::RegisteredEntities;

/// A checked exchange, ready to be written.
struct Transition {
    span: Span,
    replacement: String,
    cursor_after: usize,
}

/// What one recorded delta would do, if the text still admits it.
///
/// [`None`] when the recorded range reaches past the text, when the text there
/// is no longer what the entry says it exchanged, or when a placeholder now
/// covers the range: a placeholder stands for text that is not in the field, so
/// writing through one would leave the record and the text saying different
/// things.
fn plan(
    text: &str,
    entities: &RegisteredEntities,
    start: usize,
    expected: &str,
    replacement: &str,
    cursor_after: usize,
) -> Option<Transition> {
    let end = start.checked_add(expected.len())?;
    if text.get(start..end) != Some(expected) {
        return None;
    }
    let span = Span::new(start, end)?;
    let covered = if span.is_empty() {
        entities.entity_containing(text, start).is_some()
    } else {
        entities.entity_overlapping(span).is_some()
    };
    if covered {
        return None;
    }
    Some(Transition {
        span,
        replacement: replacement.to_owned(),
        cursor_after,
    })
}

impl Editor {
    /// Walks the most recent edit back, and answers whether it went.
    ///
    /// An entry the text no longer admits clears the history in both
    /// directions, because the entries before it were recorded against a text
    /// that this one proves is gone.
    pub fn undo(&mut self, tracer: &Tracer) -> bool {
        let planned = {
            let Some(edit) = self.history.next_undo() else {
                return false;
            };
            plan(
                self.composer.text(),
                &self.entities,
                edit.start(),
                edit.inserted(),
                edit.removed(),
                edit.cursor().before(),
            )
        };
        let Some(transition) = planned else {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "text edit history dropped reason=invalid_transition operation=undo"
            );
            self.history.clear();
            return false;
        };

        self.apply(tracer, &transition);
        self.history.undo();
        true
    }

    /// Walks the most recently undone edit forward again, on the same terms.
    pub fn redo(&mut self, tracer: &Tracer) -> bool {
        let planned = {
            let Some(edit) = self.history.next_redo() else {
                return false;
            };
            plan(
                self.composer.text(),
                &self.entities,
                edit.start(),
                edit.removed(),
                edit.inserted(),
                edit.cursor().after(),
            )
        };
        let Some(transition) = planned else {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "text edit history dropped reason=invalid_transition operation=redo"
            );
            self.history.clear();
            return false;
        };

        self.apply(tracer, &transition);
        self.history.redo();
        true
    }

    /// Writes a checked transition, and puts the field back to a resting state.
    ///
    /// Everything a person was in the middle of is closed: the model picker, the
    /// column being aimed at, the file list's place, and the notice saying the
    /// field is full. The text just jumped somewhere they did not type it, so
    /// none of that is still about what is on screen.
    fn apply(&mut self, tracer: &Tracer, transition: &Transition) {
        let span = transition.span;
        self.entities.discard_pending_auto_separator();
        if !span.is_empty() {
            self.entities.adjust_for_delete(tracer, span);
            let removed = self.composer.delete_range(span.start(), span.end());
            debug_assert!(removed, "the plan checked the range is text that is there");
        }
        self.composer.set_cursor(span.start());
        if !transition.replacement.is_empty() {
            self.composer.insert(&transition.replacement);
            self.entities
                .shift_for_insert(tracer, span.start(), transition.replacement.len());
        }
        self.composer.set_cursor(transition.cursor_after);
        self.vertical.reset();
        self.pickers.clear_model_picker_flow();
        self.pickers.reconcile_inline_picker_after_edit(&self.composer);
        self.pickers.reset_active_completion_index();
        self.pickers.reset_file_picker();
        self.rejection.clear();
    }
}

#[cfg(test)]
mod tests;
