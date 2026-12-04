//! Cutting part of a line out of the composer and putting it back later.
//!
//! Two consequences run through everything here. A cut never takes half a
//! placeholder, so the requested range grows until it holds every placeholder
//! it touches, and refuses outright if growing would leave the line. And a
//! placeholder is renumbered on the way back in, because the numbers it had
//! when it was cut may since have been handed to something else, which is why
//! putting text back needs fresh image numbers and fresh snapshots rather than
//! the ones the cut text remembers.

use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_images::{
    SnapshotCopier, find_by_id, image_placeholder, project_offset_through_placeholder_rewrite,
};
use trogonai_harness_text::TextCursor;
use trogonai_harness_types::{ImageId, ImageToken, Span, chat::ImageAttachment};

use crate::constants::TRACE_SCOPE;
use crate::editor::Editor;
use crate::entities::{SkillToken, image_token_is_placed_in};
use crate::paste::{PastedBlock, PastedBlocks};
use crate::replacement::{ImageBlocks, forget_image};

/// What putting the cut text back did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Yank {
    /// Nothing has been cut, so there was nothing to put back.
    Inactive,
    /// The message would have gone over its ceiling, needing this many bytes.
    LimitExceeded(usize),
    /// The text went in, carrying this many images with it.
    Inserted(usize),
}

/// Why a cut or a yank could not be carried out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum KillError {
    /// The cut text no longer agrees with the placeholders written in it.
    #[error("the cut text no longer agrees with the placeholders written in it")]
    InvalidPayload,
    /// The range is not one the composer text admits.
    #[error("the range is not one the composer text admits")]
    InvalidRange,
    /// A placeholder in the range stands for an image nobody is holding.
    #[error("a placeholder in the range stands for an image nobody is holding")]
    MissingImage,
    /// The cut text carries images and nobody was handed over to hold them.
    #[error("the cut text carries images and nobody was handed over to hold them")]
    MissingImageOwner,
    /// There are no image numbers left to hand out.
    #[error("there are no image numbers left to hand out")]
    IdsExhausted,
    /// An image's snapshot could not be copied, so the yank was abandoned.
    #[error("an image's snapshot could not be copied")]
    SnapshotUnavailable,
}

/// The line a cursor is on, and where on it the cursor sits.
///
/// The three offsets are formed together so nothing can measure a cursor against a line it is
/// not on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LineBounds {
    line: Span,
    cursor: usize,
}

impl LineBounds {
    /// A stretch of text a cut is confined to, with the cursor inside it.
    ///
    /// A selection is its own boundary: what is selected is what a cut takes,
    /// whichever line it started on, so the selection stands in for the line
    /// rather than being measured against one.
    #[must_use]
    pub const fn new(line: Span, cursor: usize) -> Self {
        Self { line, cursor }
    }

    /// The logical line `cursor` is on in `text`.
    ///
    /// A cursor past the end sits at the end, and one inside a character sits at
    /// that character's start, both of which [`TextCursor`] settles.
    #[must_use]
    pub fn of(text: &str, cursor: usize) -> Self {
        let cursor = TextCursor::new(text, cursor);
        Self {
            line: Span::new(cursor.line_start().at(), cursor.line_end().at()).unwrap_or_else(Span::empty),
            cursor: cursor.at(),
        }
    }

    /// The line, from its first byte to the byte before its newline.
    #[must_use]
    pub const fn line(self) -> Span {
        self.line
    }

    /// Where the cursor sits on the line.
    #[must_use]
    pub const fn cursor(self) -> usize {
        self.cursor
    }

    /// Where the line begins.
    #[must_use]
    pub const fn start(self) -> usize {
        self.line.start()
    }

    /// Where the line ends, before its newline.
    #[must_use]
    pub const fn end(self) -> usize {
        self.line.end()
    }
}

/// What a yank needs from the turn it is being pasted into.
///
/// They travel together because none of them means anything without the others: the numbering
/// has to start somewhere nothing is using, the snapshots have to be copied by somebody who can
/// reach a filesystem, and both only matter because the images end up held by the turn rather
/// than by the composer.
pub struct Yanking<'turn> {
    /// The images the turn is holding, which the yanked ones join.
    pub images: Option<&'turn mut ImageBlocks>,
    /// Who can give a yanked image its own copy of the original's snapshot.
    pub copier: &'turn dyn SnapshotCopier,
    /// The first image number nothing else has been given.
    pub first_image_id: usize,
    /// The most the message may hold once the text is in.
    pub max_len: usize,
}

/// The text most recently cut out of the composer, and what it stood for.
///
/// The spans here are relative to [`Self::text`], not to the composer, because the composer the
/// text goes back into is unlikely to be the one it came from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KillRing {
    text: String,
    images: Vec<ImageAttachment>,
    image_tokens: Vec<ImageToken>,
    skill_tokens: Vec<SkillToken>,
}

impl KillRing {
    /// A ring holding nothing.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            text: String::new(),
            images: Vec::new(),
            image_tokens: Vec::new(),
            skill_tokens: Vec::new(),
        }
    }

    /// The text that was cut.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The images the cut text's placeholders stand for.
    #[must_use]
    pub fn images(&self) -> &[ImageAttachment] {
        &self.images
    }

    /// The image placeholders written in the cut text.
    #[must_use]
    pub fn image_tokens(&self) -> &[ImageToken] {
        &self.image_tokens
    }

    /// The skill tokens written in the cut text.
    #[must_use]
    pub fn skill_tokens(&self) -> &[SkillToken] {
        &self.skill_tokens
    }

    /// Whether nothing has been cut.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Forgets what was cut.
    pub fn clear(&mut self) {
        *self = Self::new();
    }

    /// Forgets what was cut, saying so when there was something to forget.
    ///
    /// A new session must not be able to yank the last one's text back, and the
    /// trace line is what makes the drop visible when somebody wonders where
    /// their cut went.
    pub fn reset_for_session(&mut self, tracer: &Tracer) {
        if !self.text.is_empty() {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "kill ring dropped bytes={} images={} skills={} reason=session_reset",
                self.text.len(),
                self.images.len(),
                self.skill_tokens.len()
            );
        }
        self.clear();
    }

    /// Cuts `requested` out of the composer, growing it to whole placeholders.
    ///
    /// Answers whether anything was cut. Nothing is cut when the range is empty
    /// or when growing it to hold the placeholders it touches would run off the
    /// line, because a cut that took half a line's worth of somebody else's
    /// paste is worse than a cut that does nothing.
    ///
    /// # Errors
    ///
    /// [`KillError::InvalidRange`] when the grown range is not text the composer
    /// admits, and [`KillError::MissingImage`] when a placeholder inside it
    /// stands for an image the caller is not holding.
    pub fn delete_range(
        &mut self,
        tracer: &Tracer,
        editor: &mut Editor,
        mut images: Option<&mut ImageBlocks>,
        bounds: LineBounds,
        requested: Span,
    ) -> Result<bool, KillError> {
        if requested.is_empty() {
            return Ok(false);
        }
        let Some(actual) = actual_delete_range(editor.entities.pastes(), editor.entities.images(), bounds, requested)
        else {
            return Ok(false);
        };

        let payload = capture_payload(editor, images.as_deref(), actual)?;

        editor.pickers.clear_model_picker_flow();
        editor.pickers.reset_file_picker();
        for id in editor.entities.remove_backing_within(tracer, actual) {
            if let Some(held) = images.as_deref_mut() {
                forget_image(held, id);
            }
        }
        editor.delete_input_range(tracer, actual);
        editor.composer.set_cursor(actual.start());
        editor.reconcile_picker_after_edit();
        editor.rejection.clear();
        *self = payload;
        Ok(true)
    }

    /// Puts the cut text back where the cursor is, over the selection if any.
    ///
    /// The ring is left holding what it held, so the same text can be put back
    /// more than once. Each yank renumbers the images it carries and gives each
    /// one its own snapshot, so two yanks of the same cut do not end up sharing
    /// a file that either of them may later drop.
    ///
    /// # Errors
    ///
    /// [`KillError::InvalidPayload`] when the held text and the placeholders
    /// written in it no longer agree, [`KillError::MissingImageOwner`] when the
    /// text carries images and no holder was handed over, and
    /// [`KillError::SnapshotUnavailable`] when a snapshot could not be copied.
    pub fn yank(&self, tracer: &Tracer, editor: &mut Editor, into: Yanking<'_>) -> Result<Yank, KillError> {
        let Yanking {
            images,
            copier,
            first_image_id,
            max_len,
        } = into;
        if self.text.is_empty() {
            return Ok(Yank::Inactive);
        }

        let replacement_len = self.replacement_len(first_image_id)?;
        let selection = match editor.composer.selection() {
            Some(selection) => Some(Span::new(selection.start(), selection.end()).ok_or(KillError::InvalidRange)?),
            None => None,
        };
        let admitted = match selection {
            Some(range) => editor.can_replace_range(range, replacement_len, max_len),
            None => editor.can_insert(replacement_len, max_len),
        };
        if !admitted {
            return Ok(Yank::LimitExceeded(replacement_len));
        }

        let mut prepared = self.prepare_yank(first_image_id, copier)?;
        debug_assert_eq!(
            prepared.text.len(),
            replacement_len,
            "the length the ceiling was checked against is the length being written"
        );

        let image_count = prepared.images.len();
        let mut blocks = if image_count > 0 {
            Some(images.ok_or(KillError::MissingImageOwner)?)
        } else {
            None
        };
        debug_assert!(
            blocks
                .as_deref()
                .and_then(|held| held.last())
                .is_none_or(|last| last.id < first_image_id),
            "the numbering starts past everything the turn is already holding"
        );

        let insertion_start = selection.map_or_else(|| editor.composer.cursor(), Span::start);
        editor.vertical.reset();
        if let Some(range) = selection {
            editor.remove_registered_entities_overlapping(tracer, blocks.as_deref_mut(), range);
            editor.delete_input_range(tracer, range);
            editor.composer.set_cursor(range.start());
            editor.composer.clear_selection();
        }
        editor.insert_without_recording(tracer, &prepared.text);
        if let Some(held) = blocks {
            held.append(&mut prepared.images);
        }
        for token in &prepared.image_tokens {
            let span = shifted(token.span, insertion_start).ok_or(KillError::InvalidPayload)?;
            editor.entities.register_image_token(ImageToken { span, id: token.id });
        }
        for token in &prepared.skill_tokens {
            let span = shifted(token.span(), insertion_start).ok_or(KillError::InvalidPayload)?;
            editor.entities.register_skill_token(token.moved_to(span));
        }
        editor.rejection.clear();
        Ok(Yank::Inserted(image_count))
    }

    /// How long the held text will be once its placeholders are renumbered.
    ///
    /// Asked before anything is prepared, because a yank that would go over the
    /// ceiling must not have copied any snapshots on its way to being refused.
    fn replacement_len(&self, first_image_id: usize) -> Result<usize, KillError> {
        first_image_id
            .checked_add(self.image_tokens.len())
            .ok_or(KillError::IdsExhausted)?;

        let mut len = self.text.len();
        let mut previous_end = 0;
        for (index, token) in self.image_tokens.iter().enumerate() {
            if token.span.start() < previous_end || !image_token_is_placed_in(&self.text, *token) {
                return Err(KillError::InvalidPayload);
            }
            let next_id = first_image_id.checked_add(index).ok_or(KillError::IdsExhausted)?;
            len = len
                .checked_sub(token.span.len())
                .and_then(|shrunk| shrunk.checked_add(image_placeholder(next_id).len()))
                .ok_or(KillError::InvalidPayload)?;
            previous_end = token.span.end();
        }
        Ok(len)
    }

    /// The held text with its placeholders renumbered and its images copied.
    ///
    /// Checking first is the same answer and copies no snapshots on the way to refusing.
    fn prepare_yank(&self, first_image_id: usize, copier: &dyn SnapshotCopier) -> Result<Self, KillError> {
        if self.images.len() != self.image_tokens.len() {
            return Err(KillError::InvalidPayload);
        }

        let mut prepared = Self::new();
        let mut source_offset = 0;
        for (index, token) in self.image_tokens.iter().enumerate() {
            let held = self
                .images
                .get(index)
                .filter(|image| image.id == token.id.get())
                .ok_or(KillError::InvalidPayload)?;
            prepared.text.push_str(
                self.text
                    .get(source_offset..token.span.start())
                    .ok_or(KillError::InvalidPayload)?,
            );

            let next_id = first_image_id.checked_add(index).ok_or(KillError::IdsExhausted)?;
            let start = prepared.text.len();
            prepared.text.push_str(&image_placeholder(next_id));
            let span = Span::new(start, prepared.text.len()).ok_or(KillError::InvalidPayload)?;

            prepared.image_tokens.push(ImageToken {
                span,
                id: ImageId::new(next_id),
            });
            prepared
                .images
                .push(copier.copy(held, next_id).map_err(|_| KillError::SnapshotUnavailable)?);
            source_offset = token.span.end();
        }
        prepared
            .text
            .push_str(self.text.get(source_offset..).ok_or(KillError::InvalidPayload)?);

        for token in &self.skill_tokens {
            if !token.is_placed_in(&self.text) {
                return Err(KillError::InvalidPayload);
            }
            let span = self.project(&prepared.image_tokens, token.span())?;
            prepared.skill_tokens.push(token.moved_to(span));
        }
        Ok(prepared)
    }

    /// Where `span` ends up once the held placeholders are renumbered.
    fn project(&self, target_tokens: &[ImageToken], span: Span) -> Result<Span, KillError> {
        let start = project_offset_through_placeholder_rewrite(
            &self.image_tokens,
            target_tokens,
            self.text.len(),
            span.start(),
        )
        .ok_or(KillError::InvalidPayload)?;
        let end =
            project_offset_through_placeholder_rewrite(&self.image_tokens, target_tokens, self.text.len(), span.end())
                .ok_or(KillError::InvalidPayload)?;
        Span::new(start, end).ok_or(KillError::InvalidPayload)
    }
}

/// `span` written `by` bytes further along.
fn shifted(span: Span, by: usize) -> Option<Span> {
    Span::new(span.start().checked_add(by)?, span.end().checked_add(by)?)
}

/// The range that actually gets cut, or `None` if it would leave the line.
///
/// A range that touches part of a placeholder grows to hold all of it, and
/// growing can make it touch another, so this repeats until nothing changes.
fn actual_delete_range(
    pastes: &PastedBlocks,
    image_tokens: &[ImageToken],
    bounds: LineBounds,
    requested: Span,
) -> Option<Span> {
    if requested.is_empty() {
        return Some(requested);
    }

    let mut actual = requested;
    loop {
        let mut changed = false;
        let spans = pastes
            .blocks()
            .iter()
            .map(PastedBlock::span)
            .chain(image_tokens.iter().map(|token| token.span));
        for span in spans {
            if !actual.overlaps(span) || actual.contains_span(span) {
                continue;
            }
            actual = Span::new(actual.start().min(span.start()), actual.end().max(span.end()))?;
            if !bounds.line().contains_span(actual) {
                return None;
            }
            changed = true;
        }
        if !changed {
            return Some(actual);
        }
    }
}

/// What the composer holds across `actual`, ready to be held on to instead.
///
/// The text is captured expanded, so a paste's placeholder is replaced by the
/// paste itself: what is put back later is the words somebody pasted, not a
/// reference to a paste the composer has since let go of. Image and skill
/// tokens survive as tokens, because those are renumbered rather than expanded.
fn capture_payload(editor: &Editor, images: Option<&ImageBlocks>, actual: Span) -> Result<KillRing, KillError> {
    let text = editor.composer.text();
    let pastes = editor.entities.pastes();

    let mut payload = KillRing::new();
    payload.text = pastes
        .expand_range(text, actual)
        .ok_or(KillError::InvalidRange)?
        .into_owned();
    let origin = pastes
        .project_offset(text, actual.start())
        .ok_or(KillError::InvalidRange)?;

    for token in editor.entities.images() {
        if !actual.contains_span(token.span) || !image_token_is_placed_in(text, *token) {
            continue;
        }
        let held = images.ok_or(KillError::MissingImage)?;
        let attachment = find_by_id(held, token.id.get()).ok_or(KillError::MissingImage)?;
        let span = project_kill_span(editor, actual, origin, token.span)?;
        payload.image_tokens.push(ImageToken { span, id: token.id });
        payload.images.push(attachment.clone());
    }

    for token in editor.entities.skills() {
        if !actual.contains_span(token.span()) || !token.is_placed_in(text) {
            continue;
        }
        let span = project_kill_span(editor, actual, origin, token.span())?;
        let owns_separator = token.owns_trailing_separator()
            && token.span().end() < actual.end()
            && text.as_bytes().get(token.span().end()) == Some(&b' ');
        payload.skill_tokens.push(token.copied_to(span, owns_separator));
    }
    Ok(payload)
}

/// Where `span` sits in the captured text, which has its pastes spelled out.
fn project_kill_span(editor: &Editor, actual: Span, origin: usize, span: Span) -> Result<Span, KillError> {
    let start = project_kill_offset(editor, actual, origin, span.start())?;
    let end = project_kill_offset(editor, actual, origin, span.end())?;
    Span::new(start, end).ok_or(KillError::InvalidRange)
}

/// Where `raw_offset` sits in the captured text, counted from its start.
fn project_kill_offset(editor: &Editor, actual: Span, origin: usize, raw_offset: usize) -> Result<usize, KillError> {
    if raw_offset < actual.start() || raw_offset > actual.end() {
        return Err(KillError::InvalidRange);
    }
    editor
        .entities
        .pastes()
        .project_offset(editor.composer.text(), raw_offset)
        .and_then(|projected| projected.checked_sub(origin))
        .ok_or(KillError::InvalidRange)
}

#[cfg(test)]
mod tests;
