//! What Control-W, Control-U, Control-K and Control-Y reach over.
//!
//! Two rules decide the range. A selection wins outright: while something is
//! selected, every one of the three cut keys takes the selection and nothing
//! else, because the person pointed at what they meant. Otherwise a cut is
//! confined to the logical line the cursor is on, so Control-K at the end of a
//! line takes the newline and stops rather than swallowing the line below.
//!
//! What the undo stack is told is decided the same way [`Editor::delete_range`]
//! decides it: an edit that touches a placeholder is a boundary rather than a
//! step, because putting the text back would not bring back what the
//! placeholder stood for.

use trogonai_harness_host::Tracer;
use trogonai_harness_text::TextCursor;
use trogonai_harness_types::Span;

use crate::editor::Editor;
use crate::entities::RegisteredEntities;
use crate::history::{CursorSpan, Edit};
use crate::kill_ring::{KillError, KillRing, LineBounds, Yank, Yanking};
use crate::replacement::ImageBlocks;

/// How far one press of a cut key reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CutKind {
    /// Control-W: the run of separators before the cursor, and the word before that.
    WhitespaceWordLeft,
    /// Control-U: back to the start of the line.
    LineStart,
    /// Control-K: on to the end of the line, or the newline itself when already there.
    LineEnd,
}

/// A range to cut, and the stretch of text it was worked out inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Request {
    /// What the cut is confined to, which the ring will not let it grow past.
    bounds: LineBounds,
    /// What the key press names.
    range: Span,
}

impl Editor {
    /// Cuts what `kind` reaches into `ring`, and answers whether anything moved.
    ///
    /// # Errors
    ///
    /// [`KillError`] when the composer and what is written against it do not
    /// agree about the range. Nothing is cut and the ring still holds whatever
    /// it held.
    pub fn cut(
        &mut self,
        tracer: &Tracer,
        ring: &mut KillRing,
        images: Option<&mut ImageBlocks>,
        kind: CutKind,
    ) -> Result<bool, KillError> {
        if kind == CutKind::WhitespaceWordLeft {
            self.vertical.reset();
        }
        let Some(request) = cut_request(self, kind) else {
            return Ok(false);
        };

        let recorded = self.prepare_history(request.range, "", request.range.start());
        let changed = ring.delete_range(tracer, self, images, request.bounds, request.range)?;
        if changed {
            match recorded {
                Some(edit) => self.history.record(edit),
                None => self.history.clear(),
            }
        }
        Ok(changed)
    }

    /// Puts what `ring` holds back where the cursor is, over any selection.
    ///
    /// # Errors
    ///
    /// [`KillError`] when what the ring holds cannot be put back as it stands.
    /// The composer is left exactly as it was in every such case.
    pub fn yank(&mut self, tracer: &Tracer, ring: &KillRing, into: Yanking<'_>) -> Result<Yank, KillError> {
        let recorded = self.prepare_yank_history(ring);
        let result = ring.yank(tracer, self, into)?;
        if matches!(result, Yank::Inserted(_)) {
            match recorded {
                Some(edit) => self.history.record(edit),
                None => self.history.clear(),
            }
        }
        Ok(result)
    }

    /// The entry a yank leaves behind, or `None` where undo cannot go.
    ///
    /// A ring carrying images or skill tokens is a boundary whatever it lands
    /// on, because walking the insertion back would leave the text without the
    /// things the placeholders in it stand for.
    fn prepare_yank_history(&self, ring: &KillRing) -> Option<Edit> {
        let selection = self
            .composer
            .selection()
            .and_then(|selection| Span::new(selection.start(), selection.end()));
        let structured = !ring.images().is_empty()
            || !ring.image_tokens().is_empty()
            || !ring.skill_tokens().is_empty()
            || selection.is_some_and(|range| self.entities.entity_overlapping(range).is_some());
        if structured {
            return None;
        }

        let start = selection.map_or_else(|| self.composer.cursor(), Span::start);
        let removed = selection
            .and_then(|range| self.composer.text().get(range.start()..range.end()))
            .unwrap_or_default();
        Some(Edit::new(
            start,
            removed,
            ring.text(),
            CursorSpan::new(self.composer.cursor(), start.saturating_add(ring.text().len())),
        ))
    }
}

/// What `kind` names in `editor`, or `None` when it names nothing.
fn cut_request(editor: &Editor, kind: CutKind) -> Option<Request> {
    if let Some(selection) = editor.composer.selection() {
        let range = Span::new(selection.start(), selection.end())?;
        return Some(Request {
            bounds: LineBounds::new(range, selection.end()),
            range,
        });
    }

    let text = editor.composer.text();
    let bounds = LineBounds::of(text, editor.composer.cursor());
    let range = match kind {
        CutKind::WhitespaceWordLeft => whitespace_word_left(text, bounds, &editor.entities),
        CutKind::LineStart => Span::new(bounds.start(), bounds.cursor()),
        CutKind::LineEnd => Span::new(bounds.cursor(), line_end_reach(text, bounds)),
    }?;
    if range.is_empty() {
        return None;
    }
    Some(Request { bounds, range })
}

/// Where Control-K stops: the end of the line, or past the newline ending it.
///
/// A cursor already at the end of a line has nothing on the line left to take,
/// so the newline itself goes and the line below joins this one.
const fn line_end_reach(text: &str, bounds: LineBounds) -> usize {
    if bounds.cursor() == bounds.end() && bounds.end() < text.len() {
        bounds.end().saturating_add(1)
    } else {
        bounds.end()
    }
}

/// What Control-W reaches back over from the cursor.
///
/// The separators the cursor sits after go first, then the word before them,
/// and a placeholder ending where the word would have started is taken whole
/// rather than being walked into a character at a time.
fn whitespace_word_left(text: &str, bounds: LineBounds, entities: &RegisteredEntities) -> Option<Span> {
    let mut start = bounds.cursor();
    while start > bounds.start() {
        let previous = TextCursor::new(text, start).previous_character().at();
        if !is_separator_at(text, previous) {
            break;
        }
        start = previous;
    }
    while start > bounds.start() {
        if let Some(entity) = entities.entity_ending_at(text, start) {
            start = entity.span().start();
            break;
        }
        let previous = TextCursor::new(text, start).previous_character().at();
        if is_separator_at(text, previous) {
            break;
        }
        start = previous;
    }
    Span::new(start, bounds.cursor())
}

/// Whether the character at `at` is one Control-W treats as a gap.
fn is_separator_at(text: &str, at: usize) -> bool {
    text.get(at..)
        .and_then(|rest| rest.chars().next())
        .is_some_and(|character| character.is_ascii_whitespace())
}

#[cfg(test)]
mod tests;
