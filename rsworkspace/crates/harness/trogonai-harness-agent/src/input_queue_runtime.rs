//! Reviewing and editing prompts while the worker queue is paused.

use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_images::{
    ImageCatalogError, SnapshotDiscarder, discard_unreferenced_snapshots, match_image_placeholder,
};
use trogonai_harness_input::{PastedBlocks, SkillToken};
use trogonai_harness_interaction::Runtime as InputRuntime;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::{ImageId, ImageToken, Span};

use crate::prompt_queue::{QueueReviewDraft, QueueReviewReason, QueuedPromptDraft, SkillBinding, SkillDisplaySpan};
use crate::worker_runtime::WorkerRuntime;

use crate::constants::INPUT_QUEUE_RUNTIME_TRACE_SCOPE;

/// One queued prompt as it is being reviewed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewEntry {
    /// The worker's editable projection of the queued prompt.
    pub draft: QueuedPromptDraft,
    dirty: bool,
}

impl ReviewEntry {
    fn new(mut draft: QueuedPromptDraft) -> Self {
        if draft.review_draft.is_none() {
            draft.review_draft = Some(QueueReviewDraft {
                input: draft.prompt.clone(),
                image_tokens: image_tokens_for_queued_prompt(&draft.prompt, &draft.images),
                skill_display_spans: draft.skill_display_spans.clone(),
                ..QueueReviewDraft::default()
            });
        }
        Self { draft, dirty: false }
    }

    #[expect(clippy::expect_used, reason = "`ReviewEntry::new` gives every entry a visual draft")]
    fn review(&self) -> &QueueReviewDraft {
        self.draft
            .review_draft
            .as_ref()
            .expect("every review entry has a visual draft")
    }
}

/// The paused queue snapshot and the card currently shown in the composer.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct QueueReviewState {
    entries: Vec<ReviewEntry>,
    selected_index: Option<usize>,
    reason: Option<QueueReviewReason>,
    visible: bool,
    selected_dirty: bool,
}

impl QueueReviewState {
    /// Whether a queue review is under way, including while its card is hidden.
    #[must_use]
    pub const fn active(&self) -> bool {
        self.reason.is_some()
    }

    /// The prompts captured when the review opened, in FIFO order.
    #[must_use]
    pub fn entries(&self) -> &[ReviewEntry] {
        &self.entries
    }

    /// The selected queue index.
    #[must_use]
    pub const fn selected_index(&self) -> Option<usize> {
        self.selected_index
    }

    /// Why the queue is paused.
    #[must_use]
    pub const fn reason(&self) -> Option<QueueReviewReason> {
        self.reason
    }

    /// Whether the selected prompt is occupying the composer.
    #[must_use]
    pub const fn visible(&self) -> bool {
        self.visible
    }

    /// Forgets the review snapshot.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Whether a submitted composer value adds a prompt or replaces reviewed ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptAdmission {
    /// The composer is a new prompt.
    Enqueue,
    /// The composer replaced the selected queued prompt.
    Replaced,
}

/// Which neighboring queued prompt to visit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueDirection {
    /// Visit an older prompt.
    Older,
    /// Visit a newer prompt, or hide the newest prompt.
    Newer,
}

/// The editable composer projection submitted for a visible queue card.
#[derive(Debug, Clone, Copy)]
pub struct SubmittedReview<'review> {
    /// Raw composer text, before paste expansion.
    pub input: &'review str,
    /// Paste placeholders and their backing text.
    pub pasted_blocks: &'review PastedBlocks,
    /// Image placeholders still registered in the text.
    pub image_tokens: &'review [ImageToken],
    /// Skill mentions still registered in the text.
    pub skill_tokens: &'review [SkillToken],
}

/// Why a queue-review operation could not be completed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum QueueReviewError {
    /// The selected queue index is absent or outside the captured snapshot.
    #[error("the queued-prompt review selection is missing")]
    SelectionMissing,
    /// A captured turn left the worker queue before its edit was committed.
    #[error("a queued prompt is no longer available")]
    PromptNoLongerAvailable,
    /// An edit would make the prompt's authorized image catalog inconsistent.
    #[error(transparent)]
    Images(#[from] ImageCatalogError),
}

/// The application-level queue review coordinator.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct InputQueueRuntime {
    state: QueueReviewState,
}

impl InputQueueRuntime {
    /// A coordinator with no review under way.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            state: QueueReviewState {
                entries: Vec::new(),
                selected_index: None,
                reason: None,
                visible: false,
                selected_dirty: false,
            },
        }
    }

    /// The review state a surface renders.
    #[must_use]
    pub const fn state(&self) -> &QueueReviewState {
        &self.state
    }

    /// Cancels the active turn, pauses its queue, and opens the newest prompt.
    pub fn request_cancel_and_open(
        &mut self,
        worker: &mut WorkerRuntime,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        let paused = worker.request_cancel_with_queue_review(tracer);
        self.open_after_pause(paused, worker, input, pending_images, discarder, tracer)
    }

    /// Pauses the queue after a modal cancellation and opens its newest prompt.
    pub fn pause_and_open_after_modal_cancel(
        &mut self,
        worker: &mut WorkerRuntime,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        let paused = worker.begin_queue_review(QueueReviewReason::PostCancel, tracer);
        self.open_after_pause(paused, worker, input, pending_images, discarder, tracer)
    }

    /// Moves through a paused queue, opening it on an empty composer as needed.
    pub fn route_vertical(
        &mut self,
        direction: QueueDirection,
        worker: &mut WorkerRuntime,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        if self.state.active() {
            if self.state.visible {
                let index = self.selected_index()?;
                match direction {
                    QueueDirection::Older if index > 0 => {
                        if self.state.selected_dirty {
                            self.stash_selected(input, pending_images)?;
                        }
                        self.state.selected_index = Some(index - 1);
                        if let Err(error) = self.load_selected(input, pending_images, discarder, tracer) {
                            self.state.selected_index = Some(index);
                            let _ = self.load_selected(input, pending_images, discarder, tracer);
                            return Err(error);
                        }
                        self.trace_navigation("older", tracer);
                    }
                    QueueDirection::Newer if index + 1 < self.state.entries.len() => {
                        if self.state.selected_dirty {
                            self.stash_selected(input, pending_images)?;
                        }
                        self.state.selected_index = Some(index + 1);
                        if let Err(error) = self.load_selected(input, pending_images, discarder, tracer) {
                            self.state.selected_index = Some(index);
                            let _ = self.load_selected(input, pending_images, discarder, tracer);
                            return Err(error);
                        }
                        self.trace_navigation("newer", tracer);
                    }
                    QueueDirection::Newer => {
                        self.hide_draft(input, pending_images, discarder, tracer)?;
                    }
                    QueueDirection::Older => {}
                }
                return Ok(true);
            }

            if direction == QueueDirection::Older && composer_is_empty(input, pending_images) {
                self.load_selected(input, pending_images, discarder, tracer)?;
                return Ok(true);
            }
            return Ok(false);
        }

        if direction != QueueDirection::Older || !composer_is_empty(input, pending_images) {
            return Ok(false);
        }
        if !worker.begin_queue_review(QueueReviewReason::Manual, tracer) {
            return Ok(false);
        }
        self.ensure_open(
            QueueReviewReason::Manual,
            worker,
            input,
            pending_images,
            discarder,
            tracer,
        )
    }

    /// Records that an edit changed the visible queued prompt.
    pub fn mark_visible_selection_dirty(&mut self) {
        if self.state.visible {
            self.state.selected_dirty = true;
        }
    }

    /// Hides the queued prompt currently occupying the composer.
    pub fn hide_visible_draft(
        &mut self,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        if !self.state.visible {
            return Ok(false);
        }
        self.hide_draft(input, pending_images, discarder, tracer)?;
        Ok(true)
    }

    /// Whether Escape may discard a hidden queue opened by cancellation.
    #[must_use]
    pub fn post_cancel_all_available(&self, input: &InputRuntime, pending_images: &[ImageAttachment]) -> bool {
        self.state.active()
            && self.state.reason == Some(QueueReviewReason::PostCancel)
            && !self.state.visible
            && composer_is_empty(input, pending_images)
    }

    /// Discards every prompt from a hidden post-cancel review.
    pub fn cancel_all_hidden_post_cancel_queued(
        &mut self,
        worker: &mut WorkerRuntime,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> bool {
        if !self.post_cancel_all_available(input, pending_images) {
            return false;
        }
        let dropped = self.state.entries.len();
        let mut retained = input.kill_ring().images().to_vec();
        retained.extend(pending_images.iter().cloned());
        worker.clear_queued_prompts(&retained, discarder, tracer);
        self.state.clear();
        input.resetting().clear_current(tracer);
        self.release_pending_images(input, pending_images, discarder);
        trace_log!(
            tracer,
            INPUT_QUEUE_RUNTIME_TRACE_SCOPE,
            "event=queue_review_cancelled_all dropped={dropped}"
        );
        true
    }

    /// Commits every stashed edit and resumes a paused queue unchanged otherwise.
    pub fn submit_paused_queue_unchanged(
        &mut self,
        worker: &mut WorkerRuntime,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        if !self.state.active() && worker.queue_review_reason().is_none() {
            return Ok(false);
        }
        if !self.commit_dirty_entries(worker, discarder, tracer)? {
            return Err(QueueReviewError::PromptNoLongerAvailable);
        }
        input.resetting().clear_current(tracer);
        self.release_pending_images(input, pending_images, discarder);
        self.finish_review(worker, "unchanged_queue", tracer);
        Ok(true)
    }

    /// Deletes an empty visible queue card, selecting its nearest neighbor.
    pub fn delete_empty_visible_draft(
        &mut self,
        worker: &mut WorkerRuntime,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        if !self.state.visible || !composer_is_empty(input, pending_images) {
            return Ok(false);
        }
        let index = self.selected_index()?;
        let turn_id = self.state.entries[index].draft.turn_id;
        let mut retained = input.kill_ring().images().to_vec();
        retained.extend(pending_images.iter().cloned());
        if !worker.delete_queued_prompt_draft(turn_id, &retained, discarder, tracer) {
            return Err(QueueReviewError::PromptNoLongerAvailable);
        }

        self.state.entries.remove(index);
        let remaining = self.state.entries.len();
        if remaining == 0 {
            input.resetting().clear_current(tracer);
            self.finish_review(worker, "deleted_last_prompt", tracer);
            self.release_pending_images(input, pending_images, discarder);
            return Ok(true);
        }

        self.state.selected_index = Some(index.min(remaining - 1));
        self.state.visible = false;
        self.state.selected_dirty = false;
        self.load_selected(input, pending_images, discarder, tracer)?;
        Ok(true)
    }

    /// Applies the submitted composer to the visible queue card.
    pub fn prompt_admission(
        &mut self,
        worker: &mut WorkerRuntime,
        review: SubmittedReview<'_>,
        pending_images: &[ImageAttachment],
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<PromptAdmission, QueueReviewError> {
        if !self.state.active() || !self.state.visible {
            return Ok(PromptAdmission::Enqueue);
        }
        self.write_selected_draft(
            review.input,
            pending_images,
            review.pasted_blocks,
            review.image_tokens,
            review.skill_tokens,
        )?;
        if !self.commit_dirty_entries(worker, discarder, tracer)? {
            return Err(QueueReviewError::PromptNoLongerAvailable);
        }
        self.finish_review(worker, "edited_prompts", tracer);
        Ok(PromptAdmission::Replaced)
    }

    /// Resumes a review after a new prompt was accepted onto the queue.
    pub fn resume_after_new_prompt(&mut self, worker: &mut WorkerRuntime, tracer: &Tracer) {
        if self.state.active() || worker.queue_review_reason().is_some() {
            self.finish_review(worker, "new_prompt", tracer);
        }
    }

    /// Forgets the application-side review snapshot.
    pub fn reset(&mut self) {
        self.state.clear();
    }

    fn open_after_pause(
        &mut self,
        paused: bool,
        worker: &WorkerRuntime,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        if !paused {
            return Ok(false);
        }
        if self.state.active() {
            self.state.reason = Some(QueueReviewReason::PostCancel);
            return Ok(true);
        }
        self.ensure_open(
            QueueReviewReason::PostCancel,
            worker,
            input,
            pending_images,
            discarder,
            tracer,
        )
    }

    fn ensure_open(
        &mut self,
        reason: QueueReviewReason,
        worker: &WorkerRuntime,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        let entries: Vec<_> = worker
            .queued_prompt_drafts()
            .into_iter()
            .map(ReviewEntry::new)
            .collect();
        if entries.is_empty() {
            return Ok(false);
        }
        let show_draft = composer_is_empty(input, pending_images);
        self.state = QueueReviewState {
            selected_index: Some(entries.len() - 1),
            entries,
            reason: Some(reason),
            visible: false,
            selected_dirty: false,
        };
        if show_draft {
            self.load_selected(input, pending_images, discarder, tracer)?;
        }
        Ok(true)
    }

    fn load_selected(
        &mut self,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<(), QueueReviewError> {
        let index = self.selected_index()?;
        let draft = self.state.entries[index].draft.clone();
        let review = self.state.entries[index].review().clone();
        self.release_pending_images(input, pending_images, discarder);
        pending_images.clone_from(&draft.images);
        input.resetting().clear_current(tracer);
        let skill_tokens = review
            .skill_display_spans
            .iter()
            .map(skill_token_from_display_span)
            .collect();
        input.editor_mut().composer_mut().set_text(&review.input);
        input.editor_mut().entities_mut().replace(
            review.pasted_blocks.into_iter().collect(),
            review.image_tokens,
            skill_tokens,
        );
        self.state.visible = true;
        self.state.selected_dirty = false;
        Ok(())
    }

    fn stash_selected(
        &mut self,
        input: &mut InputRuntime,
        pending_images: &[ImageAttachment],
    ) -> Result<(), QueueReviewError> {
        let text = input.editor().composer().text().to_owned();
        let pastes = input.editor().entities().pastes().clone();
        let images = input.editor().entities().images().to_vec();
        let skills = input.editor().entities().skills().to_vec();
        self.write_selected_draft(&text, pending_images, &pastes, &images, &skills)
    }

    fn write_selected_draft(
        &mut self,
        input: &str,
        images: &[ImageAttachment],
        pasted_blocks: &PastedBlocks,
        image_tokens: &[ImageToken],
        skill_tokens: &[SkillToken],
    ) -> Result<(), QueueReviewError> {
        let index = self.selected_index()?;
        let review = QueueReviewDraft {
            input: input.to_owned(),
            pasted_blocks: pasted_blocks.blocks().to_vec(),
            image_tokens: image_tokens.to_vec(),
            skill_display_spans: skill_tokens.iter().map(display_span_from_skill_token).collect(),
        };
        let entry = &mut self.state.entries[index];
        entry.draft.images = images.to_vec();
        entry.draft.review_draft = Some(review);
        entry.dirty = true;
        self.state.selected_dirty = false;
        Ok(())
    }

    fn commit_dirty_entries(
        &self,
        worker: &mut WorkerRuntime,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, QueueReviewError> {
        let drafts: Vec<_> = self
            .state
            .entries
            .iter()
            .filter(|entry| entry.dirty)
            .map(build_draft_for_commit)
            .collect();
        if drafts.is_empty() {
            return Ok(true);
        }
        let updated = drafts.len();
        let replaced = worker.replace_queued_prompt_drafts(&drafts, discarder, tracer)?;
        if replaced {
            trace_log!(
                tracer,
                INPUT_QUEUE_RUNTIME_TRACE_SCOPE,
                "event=queue_review_batch_committed updated={updated}"
            );
        }
        Ok(replaced)
    }

    fn hide_draft(
        &mut self,
        input: &mut InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<(), QueueReviewError> {
        if self.state.selected_dirty {
            self.stash_selected(input, pending_images)?;
        }
        input.resetting().clear_current(tracer);
        self.release_pending_images(input, pending_images, discarder);
        self.state.visible = false;
        self.state.selected_dirty = false;
        let queued = self.state.entries.len();
        trace_log!(
            tracer,
            INPUT_QUEUE_RUNTIME_TRACE_SCOPE,
            "event=queue_review_hidden queued={queued}"
        );
        Ok(())
    }

    fn finish_review(&mut self, worker: &mut WorkerRuntime, source: &str, tracer: &Tracer) {
        let queued = self.state.entries.len();
        self.state.clear();
        worker.resume_queue_review(tracer);
        trace_log!(
            tracer,
            INPUT_QUEUE_RUNTIME_TRACE_SCOPE,
            "event=queue_review_finished source={source} queued={queued}"
        );
    }

    fn selected_index(&self) -> Result<usize, QueueReviewError> {
        self.state
            .selected_index
            .filter(|&index| index < self.state.entries.len())
            .ok_or(QueueReviewError::SelectionMissing)
    }

    fn trace_navigation(&self, direction: &str, tracer: &Tracer) {
        let Some(index) = self.state.selected_index else {
            return;
        };
        let count = self.state.entries.len();
        trace_log!(
            tracer,
            INPUT_QUEUE_RUNTIME_TRACE_SCOPE,
            "event=queue_review_navigate direction={direction} index={index} count={count}"
        );
    }

    fn release_pending_images(
        &self,
        input: &InputRuntime,
        pending_images: &mut Vec<ImageAttachment>,
        discarder: &dyn SnapshotDiscarder,
    ) {
        let mut retained = input.kill_ring().images().to_vec();
        retained.extend(
            self.state
                .entries
                .iter()
                .flat_map(|entry| entry.draft.images.iter().cloned()),
        );
        discard_unreferenced_snapshots(discarder, pending_images, &retained);
        pending_images.clear();
    }
}

fn composer_is_empty(input: &InputRuntime, pending_images: &[ImageAttachment]) -> bool {
    input.editor().composer().text().is_empty() && pending_images.is_empty()
}

fn image_tokens_for_queued_prompt(prompt: &str, images: &[ImageAttachment]) -> Vec<ImageToken> {
    let mut tokens = Vec::with_capacity(images.len());
    for image in images {
        let mut found = None;
        let mut count = 0usize;
        let mut start = 0usize;
        while start < prompt.len() {
            let Some(matched) = match_image_placeholder(prompt, start) else {
                start += 1;
                continue;
            };
            if matched.id == image.id {
                count += 1;
                found = Span::new(start, start + matched.length);
            }
            start += matched.length;
        }
        if count == 1
            && let Some(span) = found
        {
            tokens.push(ImageToken {
                id: ImageId::new(image.id),
                span,
            });
        }
    }
    tokens.sort_by_key(|token| token.span.start());
    tokens
}

fn skill_token_from_display_span(span: &SkillDisplaySpan) -> SkillToken {
    let token = SkillToken::new(
        span.span,
        span.binding.name().as_str(),
        span.binding.path().to_path_buf(),
        span.display_source,
    );
    if span.owns_trailing_separator {
        token.owning_trailing_separator()
    } else {
        token
    }
}

#[expect(
    clippy::expect_used,
    reason = "a registered skill token was bound from a valid skill name"
)]
fn display_span_from_skill_token(token: &SkillToken) -> SkillDisplaySpan {
    let name =
        trogonai_harness_skills::SkillName::new(token.name()).expect("a registered skill token has a valid skill name");
    let mut span = SkillDisplaySpan::new(token.span(), SkillBinding::new(name, token.path().to_path_buf()));
    span.display_source = token.display_source();
    span.owns_trailing_separator = token.owns_trailing_separator();
    span
}

fn build_draft_for_commit(entry: &ReviewEntry) -> QueuedPromptDraft {
    let review = entry.review();
    let expanded = review
        .pasted_blocks
        .iter()
        .cloned()
        .collect::<PastedBlocks>()
        .expand(&review.input)
        .into_owned();
    let (trim_start, trimmed) = trim_ascii_boundaries(&expanded);
    let skill_display_spans = project_skill_display_spans(
        &review.input,
        &expanded,
        &review.pasted_blocks,
        &review.skill_display_spans,
        trim_start,
        trimmed.len(),
    );
    QueuedPromptDraft {
        turn_id: entry.draft.turn_id,
        prompt: trimmed.to_owned(),
        images: entry.draft.images.clone(),
        skill_display_spans,
        review_draft: Some(review.clone()),
    }
}

fn trim_ascii_boundaries(text: &str) -> (usize, &str) {
    let trimmed_start = text.trim_start_matches([' ', '\t', '\r', '\n']);
    let start = text.len() - trimmed_start.len();
    (start, trimmed_start.trim_end_matches([' ', '\t', '\r', '\n']))
}

fn project_skill_display_spans(
    raw_input: &str,
    _expanded_text: &str,
    pasted_blocks: &[trogonai_harness_input::PastedBlock],
    spans: &[SkillDisplaySpan],
    trim_start: usize,
    trimmed_len: usize,
) -> Vec<SkillDisplaySpan> {
    let blocks: PastedBlocks = pasted_blocks.iter().cloned().collect();
    spans
        .iter()
        .filter_map(|span| {
            let start = blocks.project_offset(raw_input, span.span.start())?;
            let end = blocks.project_offset(raw_input, span.span.end())?;
            if start < trim_start || end < start || end - trim_start > trimmed_len {
                return None;
            }
            let projected = Span::new(start - trim_start, end - trim_start)?;
            Some(SkillDisplaySpan {
                span: projected,
                ..span.clone()
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
