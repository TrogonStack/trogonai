//! The prompts already sent, and stepping the composer back through them.
//!
//! The unsent draft is captured on the way in and restored on the way out, so
//! walking into history and back out again is not a way to lose what somebody
//! was in the middle of writing.

use trogonai_harness_host::Tracer;
use trogonai_harness_images::{
    ImagePlaceholderMatch, SnapshotCopier, find_by_id, image_placeholder, match_image_placeholder,
    project_offset_through_placeholder_rewrite,
};
use trogonai_harness_types::{ImageId, ImageToken, Span, chat::ImageAttachment};

use crate::editor::Editor;
use crate::entities::SkillToken;
use crate::paste::{PastedBlock, PastedBlocks};
use crate::replacement::ImageBlocks;
use crate::selection_discard::discard_selection;

/// Which way a step through prompt history goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Toward what was sent earlier.
    Older,
    /// Toward what was sent later, and past the newest entry, the unsent draft.
    Newer,
}

/// What a step through prompt history did to the composer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Recall {
    /// Nothing moved, because there is nothing in that direction.
    Unchanged,
    /// Nothing moved, because the entry is longer than the field allows.
    ///
    /// Carries the length it would have had with every paste written out.
    LimitExceeded(usize),
    /// The composer holds another prompt, carrying this many images.
    Moved(usize),
}

/// Why a recall could not be carried out at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum RecallError {
    /// The recorded prompt does not describe the images its text stands for.
    #[error("the recorded prompt does not agree with the images it carries")]
    InvalidEntry,
    /// The recalled prompt carries images and nobody was lent to hold them.
    #[error("the recalled prompt carries images but nothing was lent to hold them")]
    MissingImageOwner,
    /// History says it is showing a draft it never captured.
    #[error("history is showing a draft it never captured")]
    NoCapturedDraft,
    /// The ids a recall would have to hand out run past what a number holds.
    #[error("the ids this recall would need run past what a number can hold")]
    IdsExhausted,
    /// A recorded image's snapshot could not be copied for the recall.
    #[error("a recorded image's snapshot could not be copied")]
    SnapshotUnavailable,
}

/// Where a step through history would land.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Target {
    /// Nowhere: the step is off the end in that direction.
    Unchanged,
    /// On the recorded prompt at this index.
    Entry(usize),
    /// Back on the draft that was never sent.
    Draft,
}

/// Where `step` lands from `index` in a history of `entry_count` prompts.
fn navigation_target(index: Option<usize>, entry_count: usize, step: Direction) -> Target {
    if entry_count == 0 {
        return Target::Unchanged;
    }
    if let Some(current) = index
        && current >= entry_count
    {
        return Target::Unchanged;
    }
    match step {
        Direction::Older => match index {
            Some(0) => Target::Unchanged,
            Some(current) => Target::Entry(current - 1),
            None => Target::Entry(entry_count - 1),
        },
        Direction::Newer => match index {
            Some(current) if current + 1 < entry_count => Target::Entry(current + 1),
            Some(_) => Target::Draft,
            None => Target::Unchanged,
        },
    }
}

/// One prompt as the composer held it, text and everything standing in it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Entry {
    /// The composer text, placeholders and all.
    text: String,
    /// The pastes the placeholders in the text stand for.
    pastes: PastedBlocks,
    /// The images the placeholders in the text stand for.
    images: Vec<ImageAttachment>,
    /// Where each image placeholder sits in the text.
    image_tokens: Vec<ImageToken>,
    /// Where each bound skill token sits in the text.
    skill_tokens: Vec<SkillToken>,
}

impl Entry {
    /// The prompt `text` was, together with what stood inside it.
    #[must_use]
    pub fn new(
        text: impl Into<String>,
        pastes: &[PastedBlock],
        images: &[ImageAttachment],
        image_tokens: &[ImageToken],
        skill_tokens: &[SkillToken],
    ) -> Self {
        Self {
            text: text.into(),
            pastes: pastes.iter().cloned().collect(),
            images: images.to_vec(),
            image_tokens: image_tokens.to_vec(),
            skill_tokens: skill_tokens.to_vec(),
        }
    }

    /// The composer text, placeholders and all.
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The pastes the placeholders in the text stand for.
    #[must_use]
    pub const fn pastes(&self) -> &PastedBlocks {
        &self.pastes
    }

    /// The images the placeholders in the text stand for.
    #[must_use]
    pub fn images(&self) -> &[ImageAttachment] {
        &self.images
    }

    /// Where each image placeholder sits in the text.
    #[must_use]
    pub fn image_tokens(&self) -> &[ImageToken] {
        &self.image_tokens
    }

    /// Where each bound skill token sits in the text.
    #[must_use]
    pub fn skill_tokens(&self) -> &[SkillToken] {
        &self.skill_tokens
    }

    /// Rewrites this entry so its images can be handed to the composer.
    ///
    /// The turn being written has already given out image ids, so a recalled
    /// prompt cannot reuse the ones it was recorded with. Every placeholder is
    /// renumbered from `first_image_id`, every offset that pointed past one is
    /// moved by however much the renumbering changed the text, and every
    /// snapshot is copied so the recalled prompt owns its own file.
    fn prepare_recall(&self, first_image_id: usize, copier: &dyn SnapshotCopier) -> Result<Self, RecallError> {
        if self.images.is_empty() {
            return Ok(Self::new(
                self.text.clone(),
                self.pastes.blocks(),
                &[],
                &self.image_tokens,
                &self.skill_tokens,
            ));
        }
        if self.images.len() != self.image_tokens.len() {
            return Err(RecallError::InvalidEntry);
        }
        first_image_id
            .checked_add(self.images.len())
            .ok_or(RecallError::IdsExhausted)?;

        let mut prepared = Self::default();
        let mut source_offset = 0usize;
        for (image_index, token) in self.image_tokens.iter().enumerate() {
            let attachment = self.recalled_attachment(token, source_offset)?;

            prepared.text.push_str(
                self.text
                    .get(source_offset..token.span.start())
                    .ok_or(RecallError::InvalidEntry)?,
            );
            let target_start = prepared.text.len();
            let target_id = first_image_id
                .checked_add(image_index)
                .ok_or(RecallError::IdsExhausted)?;
            let placeholder = image_placeholder(target_id);
            prepared.text.push_str(&placeholder);
            prepared.image_tokens.push(ImageToken {
                span: Span::new(target_start, target_start + placeholder.len()).ok_or(RecallError::InvalidEntry)?,
                id: ImageId::new(target_id),
            });
            prepared.images.push(
                copier
                    .copy(attachment, target_id)
                    .map_err(|_| RecallError::SnapshotUnavailable)?,
            );
            source_offset = token.span.end();
        }
        prepared
            .text
            .push_str(self.text.get(source_offset..).ok_or(RecallError::InvalidEntry)?);

        prepared.pastes = self
            .pastes
            .blocks()
            .iter()
            .map(|block| {
                Ok(PastedBlock::new(
                    block.id(),
                    block.text(),
                    self.project(&prepared.image_tokens, block.span())?,
                ))
            })
            .collect::<Result<Vec<_>, RecallError>>()?
            .into_iter()
            .collect();
        prepared.skill_tokens = self
            .skill_tokens
            .iter()
            .map(|token| Ok(token.moved_to(self.project(&prepared.image_tokens, token.span())?)))
            .collect::<Result<Vec<_>, RecallError>>()?;
        Ok(prepared)
    }

    /// The attachment `token` names, once `token` is known to describe the text.
    fn recalled_attachment(&self, token: &ImageToken, source_offset: usize) -> Result<&ImageAttachment, RecallError> {
        if !token.span.marks_text_in(self.text.len()) || token.span.start() < source_offset {
            return Err(RecallError::InvalidEntry);
        }
        let ImagePlaceholderMatch { id, length } =
            match_image_placeholder(&self.text, token.span.start()).ok_or(RecallError::InvalidEntry)?;
        if id != token.id.get() || token.span.start() + length != token.span.end() {
            return Err(RecallError::InvalidEntry);
        }
        find_by_id(&self.images, token.id.get()).ok_or(RecallError::InvalidEntry)
    }

    /// Where `span` lands once the placeholders have been renumbered.
    fn project(&self, target_tokens: &[ImageToken], span: Span) -> Result<Span, RecallError> {
        let start = project_offset_through_placeholder_rewrite(
            &self.image_tokens,
            target_tokens,
            self.text.len(),
            span.start(),
        )
        .ok_or(RecallError::InvalidEntry)?;
        let end =
            project_offset_through_placeholder_rewrite(&self.image_tokens, target_tokens, self.text.len(), span.end())
                .ok_or(RecallError::InvalidEntry)?;
        Span::new(start, end).ok_or(RecallError::InvalidEntry)
    }
}

/// What a recall needs from the turn the composer is writing into.
///
/// A recalled prompt does not arrive into nothing: the turn has already handed
/// out image ids, already holds images of its own, and already has a length it
/// will not go past. All four travel together because a recall that reads one
/// without the others cannot be right.
pub struct Recalling<'turn> {
    /// The images the turn holds, which a recalled prompt takes the place of.
    ///
    /// [`None`] says nothing is lent to hold images, which refuses any recall
    /// that carries one.
    pub images: Option<&'turn mut ImageBlocks>,
    /// Copies a recorded image's snapshot so the recall owns its own file.
    pub copier: &'turn dyn SnapshotCopier,
    /// The first image id the turn has not handed out.
    pub first_image_id: usize,
    /// The longest message the composer will hold, pastes written out.
    pub max_len: usize,
}

/// History-navigation position moved out of a [`PromptHistory`].
///
/// Entries stay with the history; only the walk through them moves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NavigationSnapshot {
    draft: Option<Entry>,
    index: Option<usize>,
}

/// The prompts already sent, and where a walk through them currently stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromptHistory {
    /// Oldest first, so index zero is the prompt sent longest ago.
    entries: Vec<Entry>,
    /// What was in the composer when the walk into history started.
    draft: Option<Entry>,
    /// Which entry the composer is showing, or none for the draft.
    index: Option<usize>,
}

impl PromptHistory {
    /// An empty history, with nothing recorded and nothing being walked.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            entries: Vec::new(),
            draft: None,
            index: None,
        }
    }

    /// How many prompts are recorded.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether nothing has been recorded.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Which entry the composer is showing, or none for the draft.
    #[must_use]
    pub const fn active_index(&self) -> Option<usize> {
        self.index
    }

    /// The prompt at `index`, oldest first.
    #[must_use]
    pub fn entry(&self, index: usize) -> Option<&Entry> {
        self.entries.get(index)
    }

    /// The text of the prompt at `index`.
    #[must_use]
    pub fn entry_text(&self, index: usize) -> Option<&str> {
        Some(self.entry(index)?.text())
    }

    /// What was in the composer when the walk into history started.
    #[must_use]
    pub const fn draft(&self) -> Option<&Entry> {
        self.draft.as_ref()
    }

    /// The text that was in the composer when the walk into history started.
    #[must_use]
    pub fn draft_text(&self) -> Option<&str> {
        Some(self.draft()?.text())
    }

    /// Whether the latest recorded prompt describes the same image set as `expected`.
    ///
    /// When the turn owner accepts a submission, the pending images may already live in the
    /// most recent history entry. A match means the caller can stop treating those snapshots as
    /// pending-only.
    #[must_use]
    pub fn claim_latest_image_snapshots(&self, expected: &[ImageAttachment]) -> bool {
        if expected.is_empty() || self.entries.is_empty() {
            return false;
        }
        let latest = self.entries.last().expect("non-empty entries");
        if latest.images().len() != expected.len() {
            return false;
        }
        latest.images().iter().zip(expected).all(|(recorded, pending)| {
            recorded.id == pending.id
                && recorded.path == pending.path
                && recorded.media_type == pending.media_type
                && recorded.snapshot_path == pending.snapshot_path
                && recorded.snapshot_sha256 == pending.snapshot_sha256
        })
    }

    /// Records a prompt as sent, keeping at most `max_entries` of them.
    ///
    /// Sending the same thing twice in a row records it once: a history that
    /// repeats itself is a history somebody has to press through.
    pub fn record(
        &mut self,
        max_entries: usize,
        text: &str,
        pastes: &[PastedBlock],
        images: &[ImageAttachment],
        image_tokens: &[ImageToken],
        skill_tokens: &[SkillToken],
    ) {
        let entry = Entry::new(text, pastes, images, image_tokens, skill_tokens);
        if self.entries.last() == Some(&entry) {
            return;
        }
        self.entries.push(entry);
        while self.entries.len() > max_entries {
            self.entries.remove(0);
        }
    }

    /// Replaces the history with text-only entries, oldest first.
    ///
    /// This is how a session file's recorded prompts arrive: the text survived
    /// being written down, and nothing that stood inside it did.
    pub fn install_text_entries<S: AsRef<str>>(&mut self, entries: &[S]) {
        self.entries = entries
            .iter()
            .map(|text| Entry::new(text.as_ref(), &[], &[], &[], &[]))
            .collect();
        self.reset_navigation();
    }

    /// Puts the walk back at the draft, forgetting whatever it captured.
    pub fn reset_navigation(&mut self) {
        self.index = None;
        self.draft = None;
    }

    /// Moves the walk out, leaving no navigation in progress.
    #[must_use]
    pub fn take_navigation(&mut self) -> NavigationSnapshot {
        NavigationSnapshot {
            draft: self.draft.take(),
            index: self.index.take(),
        }
    }

    /// Puts a previously taken walk back, forgetting whatever accumulated since.
    pub fn restore_navigation(&mut self, nav: NavigationSnapshot) {
        self.reset_navigation();
        self.draft = nav.draft;
        self.index = nav.index;
    }

    /// Forgets every recorded prompt and the walk through them.
    pub fn clear(&mut self) {
        self.entries.clear();
        self.reset_navigation();
    }

    /// Steps the composer one prompt through history.
    ///
    /// Walking in captures the unsent draft; walking back out past the newest
    /// entry restores it. Anything that would not fit under `max_len` is
    /// refused with the length it would have had, and the composer is left
    /// exactly as it was.
    ///
    /// # Errors
    ///
    /// [`RecallError`] when the recorded prompt cannot be made into something
    /// the composer can hold. The composer is untouched in every such case.
    pub fn navigate(
        &mut self,
        tracer: &Tracer,
        step: Direction,
        editor: &mut Editor,
        into: Recalling<'_>,
    ) -> Result<Recall, RecallError> {
        let Recalling {
            images,
            copier,
            first_image_id,
            max_len,
        } = into;
        let target = navigation_target(self.index, self.entries.len(), step);
        let entering_history = self.index.is_none();
        let mut prepared = match target {
            Target::Unchanged => return Ok(Recall::Unchanged),
            Target::Entry(index) => self.entries[index].prepare_recall(first_image_id, copier)?,
            Target::Draft => self.draft.clone().ok_or(RecallError::NoCapturedDraft)?,
        };

        let expanded_len = prepared.pastes.expanded_len(&prepared.text).unwrap_or(usize::MAX);
        if expanded_len > max_len {
            return Ok(Recall::LimitExceeded(expanded_len));
        }
        if !prepared.images.is_empty() && images.is_none() {
            return Err(RecallError::MissingImageOwner);
        }
        if entering_history && !editor.entities.images().is_empty() && images.is_none() {
            return Err(RecallError::MissingImageOwner);
        }
        let recalled_image_count = match target {
            Target::Draft => 0,
            _ => prepared.images.len(),
        };
        let next_paste_id = editor
            .entities
            .next_paste_id_after(prepared.pastes.blocks())
            .ok_or(RecallError::IdsExhausted)?;

        let captured_draft = entering_history.then(|| {
            Entry::new(
                editor.composer.text(),
                editor.entities.pastes().blocks(),
                images.as_deref().map_or(&[][..], Vec::as_slice),
                editor.entities.images(),
                editor.entities.skills(),
            )
        });

        replace_active_composer(tracer, editor, &mut prepared);
        if let Some(images) = images {
            *images = std::mem::take(&mut prepared.images);
        }
        editor.entities.set_next_paste_id(next_paste_id);

        if entering_history {
            self.draft = captured_draft;
        }
        match target {
            Target::Draft => {
                self.index = None;
                self.draft = None;
                Ok(Recall::Moved(0))
            }
            Target::Entry(index) => {
                self.index = Some(index);
                Ok(Recall::Moved(recalled_image_count))
            }
            Target::Unchanged => Ok(Recall::Unchanged),
        }
    }
}

/// Puts `prepared` into the composer, and settles everything it was showing.
///
/// A recall is not an edit: no picker survives it, no aimed-at column survives
/// it, and no selection survives it, because none of them mean anything against
/// text that just changed underneath them.
fn replace_active_composer(tracer: &Tracer, editor: &mut Editor, prepared: &mut Entry) {
    editor.vertical.reset();
    discard_selection(tracer, &mut editor.composer, "prompt_history_recall");
    editor.pickers.clear_model_picker_flow();

    editor.composer.swap_text(&mut prepared.text);
    editor.entities.replace(
        std::mem::take(&mut prepared.pastes),
        std::mem::take(&mut prepared.image_tokens),
        std::mem::take(&mut prepared.skill_tokens),
    );

    editor.pickers.reset_inline_picker_episode();
    editor.pickers.model_highlight_mut().reset();
    editor.pickers.reset_file_picker();
    editor.rejection.clear();
}

#[cfg(test)]
mod tests;
