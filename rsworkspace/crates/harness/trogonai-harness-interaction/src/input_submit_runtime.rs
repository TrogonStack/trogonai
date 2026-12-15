//! Classifying a composer submission before application effects run.

use std::path::PathBuf;

use trogonai_harness_commands::{SlashKind, SlashRegistry, SlashSpec, nth_slash_completion, slash_completion_count};
use trogonai_harness_input::{PastedBlocks, SkillToken, image_token_is_placed_in};
use trogonai_harness_skills::SkillSource;
use trogonai_harness_types::{ImageToken, TurnId, chat::ImageAttachment};

/// The slash picker's state relevant to submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashPicker {
    /// No slash picker was triggered by the current input.
    NotTriggered,
    /// The person dismissed the slash picker for this input episode.
    Dismissed,
    /// The slash picker is active for the current input.
    Active {
        /// Candidates remaining after filtering the slash registry.
        candidate_count: usize,
        /// Completions currently visible and eligible for selection.
        visible_completion_count: usize,
        /// The highlighted completion, wrapped by the completion count.
        selected_index: usize,
    },
}

/// The immutable state needed to classify one submit attempt.
#[derive(Debug, Clone, Copy)]
pub struct SubmissionDraft<'draft, 'specs> {
    /// Text after registered paste placeholders have been expanded.
    pub expanded_text: &'draft str,
    /// Expanded byte length, or `None` when expansion could not be measured.
    pub expanded_len: Option<usize>,
    /// Largest expanded composer input the application accepts.
    pub max_input_len: usize,
    /// Commands installed for this application.
    pub slash_registry: SlashRegistry<'specs>,
    /// Slash completion state associated with this draft.
    pub slash_picker: SlashPicker,
    /// Whether at least one image is already attached to the draft.
    pub has_pending_images: bool,
    /// Whether this application exposes direct terminal submission.
    pub direct_terminal_available: bool,
}

/// Why a submit attempt was refused before application callbacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionRefusal {
    /// Expanded paste backing exceeds the composer byte limit.
    InputLimit {
        /// Expanded bytes attempted.
        attempted_bytes: usize,
    },
}

/// Where a classified submit attempt must go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmissionRoute<'draft> {
    /// The submission was refused without changing the draft.
    Refused(SubmissionRefusal),
    /// The leading `!` is removed and the rest goes to the direct terminal.
    DirectTerminal {
        /// Command bytes after the literal leading `!`.
        command: &'draft str,
    },
    /// A local slash command is handled outside the model queue.
    SlashCommand {
        /// Resolved command text, including its leading slash.
        command: &'draft str,
        /// Whether credential preflight must succeed before handling it.
        requires_prompt_credential: bool,
    },
    /// A blank composer was submitted.
    EmptyDraft {
        /// Whether the empty text still carries pending image attachments.
        has_pending_images: bool,
    },
    /// The original expanded bytes go to prompt admission.
    Prompt {
        /// Prompt text with boundary whitespace preserved.
        text: &'draft str,
    },
}

/// All composer state consulted by one [`SubmitRuntime`] attempt.
#[derive(Debug, Clone, Copy)]
pub struct SubmitInput<'draft, 'specs> {
    /// Composer text before registered paste placeholders are expanded.
    pub raw_text: &'draft str,
    /// Text after registered paste placeholders are expanded.
    pub expanded_text: &'draft str,
    /// Expanded byte length, or `None` when expansion overflowed.
    pub expanded_len: Option<usize>,
    /// Largest expanded composer input the application accepts.
    pub max_input_len: usize,
    /// Commands installed for this application.
    pub slash_registry: SlashRegistry<'specs>,
    /// Slash completion state associated with this draft.
    pub slash_picker: SlashPicker,
    /// Registered paste backing used by `raw_text`.
    pub pasted_blocks: &'draft PastedBlocks,
    /// Image placeholder spans registered in `raw_text`.
    pub image_tokens: &'draft [ImageToken],
    /// Images currently attached to the draft.
    pub pending_images: &'draft [ImageAttachment],
    /// Whether this application exposes direct terminal submission.
    pub direct_terminal_available: bool,
}

impl<'draft, 'specs> SubmitInput<'draft, 'specs> {
    const fn classification(&self) -> SubmissionDraft<'draft, 'specs> {
        SubmissionDraft {
            expanded_text: self.expanded_text,
            expanded_len: self.expanded_len,
            max_input_len: self.max_input_len,
            slash_registry: self.slash_registry,
            slash_picker: self.slash_picker,
            has_pending_images: !self.pending_images.is_empty(),
            direct_terminal_available: self.direct_terminal_available,
        }
    }
}

/// Whether a prompt callback admitted the prepared draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptAdmission {
    /// The draft was accepted into the application queue.
    Accepted,
    /// The application declined the draft and retained the composer.
    Rejected,
}

/// Result of checking whether prompt credentials are available.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialPreflight {
    /// Submission may continue.
    Ready,
    /// Submission stays in the composer until credentials are available.
    Unavailable,
}

/// Result of asking a paused queue review to submit unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PausedQueueSubmission {
    /// An active review was accepted.
    Submitted,
    /// No paused review was active.
    NotActive,
}

/// Where a pending prompt sits between frame commit and worker handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PendingPhase {
    /// Waiting for the transcript frame to commit.
    #[default]
    AwaitingFrame,
    /// Waiting for the worker to adopt the pending turn.
    AwaitingAdoption,
    /// Adopted but not yet queued for execution.
    Adopted,
    /// Waiting for authentication before queueing.
    AwaitingAuth,
    /// Queued for the worker.
    Queued,
}

/// Why a pending phase transition was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PendingPhaseError {
    /// The submission was not in the phase the transition requires.
    #[error("invalid pending phase")]
    InvalidPendingPhase,
}

/// A skill mention bound into a pending worker prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSkillDisplaySpan {
    /// The bytes the mention occupies in the submitted prompt.
    pub span: trogonai_harness_types::Span,
    /// The skill's registered name.
    pub name: String,
    /// Where the skill lives.
    pub path: PathBuf,
    /// Which convention's directory the skill came from, when it is worth showing.
    pub display_source: Option<SkillSource>,
    /// Whether the separator after the mention belongs to the mention.
    pub owns_trailing_separator: bool,
}

impl PendingSkillDisplaySpan {
    fn from_skill_token(token: &SkillToken) -> Self {
        Self {
            span: token.span(),
            name: token.name().to_owned(),
            path: token.path().to_path_buf(),
            display_source: token.display_source(),
            owns_trailing_separator: token.owns_trailing_separator(),
        }
    }
}

/// Owned prompt payload retained while adoption completes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPromptDraft {
    /// Turn identity allocated when the pending prompt was installed.
    pub turn_id: TurnId,
    /// Prompt bytes handed to the worker once adoption finishes.
    pub prompt: String,
    /// Images sent with the prompt.
    pub images: Vec<ImageAttachment>,
    /// Skill mentions projected onto `prompt`.
    pub skill_display_spans: Vec<PendingSkillDisplaySpan>,
}

/// A prompt accepted into the pending lifecycle.
#[derive(Debug, PartialEq, Eq)]
pub struct PendingSubmission {
    /// Prompt payload retained until queueing or cancellation.
    pub draft: PendingPromptDraft,
    phase: PendingPhase,
    /// Whether credential collection already admitted this pending prompt.
    pub credential_admitted: bool,
    /// Skill refresh generation observed when the prompt was installed.
    pub skill_refresh_generation: Option<u64>,
}

impl PendingSubmission {
    /// Installs a pending prompt that already owns a non-zero turn id.
    #[must_use]
    pub fn new(draft: PendingPromptDraft) -> Self {
        debug_assert!(draft.turn_id.get() != 0, "pending draft requires a turn id");
        Self {
            draft,
            phase: PendingPhase::AwaitingFrame,
            credential_admitted: false,
            skill_refresh_generation: None,
        }
    }

    /// Current phase in the pending lifecycle.
    #[must_use]
    pub const fn phase(&self) -> PendingPhase {
        self.phase
    }

    /// Whether the worker turn-start hold remains active.
    #[must_use]
    pub const fn owns_turn_start_hold(&self) -> bool {
        !matches!(self.phase, PendingPhase::Queued)
    }

    /// Advances from frame commit to worker adoption.
    #[must_use]
    pub fn mark_frame_committed(&mut self) -> bool {
        if self.phase != PendingPhase::AwaitingFrame {
            return false;
        }
        self.phase = PendingPhase::AwaitingAdoption;
        true
    }

    /// Marks the worker as having adopted the pending turn.
    ///
    /// # Errors
    ///
    /// Returns [`PendingPhaseError::InvalidPendingPhase`] when adoption was
    /// attempted outside `.awaiting_adoption`.
    pub fn mark_adopted(&mut self) -> Result<(), PendingPhaseError> {
        if self.phase != PendingPhase::AwaitingAdoption {
            return Err(PendingPhaseError::InvalidPendingPhase);
        }
        self.phase = PendingPhase::Adopted;
        Ok(())
    }

    /// Marks the pending prompt as queued for execution.
    #[must_use]
    pub fn mark_queued(&mut self) -> bool {
        if self.phase != PendingPhase::Adopted {
            return false;
        }
        self.phase = PendingPhase::Queued;
        true
    }

    /// Moves an adopted prompt back to waiting for credentials.
    #[must_use]
    pub fn mark_awaiting_auth(&mut self) -> bool {
        if self.phase != PendingPhase::Adopted {
            return false;
        }
        self.phase = PendingPhase::AwaitingAuth;
        true
    }
}

/// Whether a pending skill refresh is still outstanding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingSkillRefresh {
    /// A refresh is still required before queueing.
    Pending,
    /// The installed generation is current.
    Current,
}

/// Process-local compaction identity stored with submission state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CompactionOperationId(u64);

impl CompactionOperationId {
    /// Wraps a process-local compaction counter value.
    #[must_use]
    pub const fn from_raw(value: u64) -> Self {
        Self(value)
    }

    /// The raw counter value.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Submission-side state shared between install, adoption, and compaction.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Prompt waiting for frame commit, adoption, or queueing.
    pub pending: Option<PendingSubmission>,
    /// Whether auth retry should re-offer the pending prompt.
    pub retry_after_auth: bool,
    /// Whether manual compaction is waiting on auth or queue admission.
    pub compaction_pending: bool,
    /// Identity only; auth retains its existing pending execution flag.
    pub compaction_operation: Option<CompactionOperationId>,
}

/// Why [`build_pending_prompt_draft`] refused to construct a draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("pending prompt draft requires a non-zero turn id")]
pub struct BuildPendingPromptDraftError;

/// Builds the owned pending prompt handed to [`PendingSubmission::new`].
///
/// # Errors
///
/// Returns [`BuildPendingPromptDraftError`] when `turn_id` is zero.
pub fn build_pending_prompt_draft(
    turn_id: TurnId,
    prompt: &str,
    images: &[ImageAttachment],
    skill_tokens: &[SkillToken],
) -> Result<PendingPromptDraft, BuildPendingPromptDraftError> {
    if turn_id.get() == 0 {
        return Err(BuildPendingPromptDraftError);
    }
    Ok(PendingPromptDraft {
        turn_id,
        prompt: prompt.to_owned(),
        images: images.to_vec(),
        skill_display_spans: skill_tokens
            .iter()
            .map(PendingSkillDisplaySpan::from_skill_token)
            .collect(),
    })
}

/// Observable result of one [`SubmitRuntime`] attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitOutcome {
    /// Expanded input exceeded the configured byte ceiling.
    InputRefused,
    /// Input was sent to the direct terminal.
    DirectTerminal,
    /// A local slash command was handled.
    SlashCommand,
    /// An image-only prompt was admitted.
    ImageOnlyPrompt,
    /// A paused queue review was submitted without changing its prompt.
    PausedQueueSubmitted,
    /// A blank composer without images was cleared.
    EmptyDraftCleared,
    /// Prompt credential preflight declined the operation.
    CredentialUnavailable,
    /// Prompt admission declined the operation.
    PromptRejected,
    /// A normal prompt was admitted and committed.
    PromptAccepted,
}

/// Application effects invoked by [`SubmitRuntime`].
///
/// The runtime retains guard ordering and commit boundaries while the composition layer
/// supplies queue, image, history, and presentation behavior.
pub trait SubmitRuntimeHandler {
    /// Error returned by an application effect.
    type Error;
    /// Owned prompt preparation produced by image extraction and entity
    /// projection.
    type PreparedPrompt;

    /// Reports that the expanded composer exceeded its byte ceiling.
    fn report_input_limit(&mut self, attempted_bytes: usize) -> Result<(), Self::Error>;

    /// Sends a command to the direct terminal.
    fn submit_direct_terminal(&mut self, command: &str) -> Result<(), Self::Error>;

    /// Checks credentials required by a prompt or command.
    fn ensure_prompt_credential(&mut self) -> Result<CredentialPreflight, Self::Error>;

    /// Handles a local slash command.
    ///
    /// `retained_prefix` carries leading image placeholders for an
    /// image-prefixed command. Implementations retain those images and clear
    /// the rest of the composer transactionally.
    fn submit_slash_command(
        &mut self,
        command: &str,
        retained_prefix: Option<&str>,
        max_prompt_history: usize,
    ) -> Result<(), Self::Error>;

    /// Attempts to enqueue a prompt containing only pending images.
    fn enqueue_image_only_prompt(&mut self) -> Result<PromptAdmission, Self::Error>;

    /// Commits an admitted image-only prompt.
    fn commit_image_only_prompt(&mut self) -> Result<(), Self::Error>;

    /// Submits an unchanged paused queue review, when one exists.
    fn submit_paused_queue_unchanged(&mut self) -> Result<PausedQueueSubmission, Self::Error>;

    /// Begins the idle transition after a prompt is accepted.
    fn begin_idle_submitted_prompt_transition(&mut self);

    /// Clears a blank draft and requests its footer update.
    fn clear_empty_draft(&mut self);

    /// Performs inline-image extraction and entity projection.
    fn prepare_prompt(&mut self, text: &str) -> Result<Self::PreparedPrompt, Self::Error>;

    /// Attempts to enqueue a fully prepared prompt.
    fn enqueue_prompt(&mut self, prompt: &mut Self::PreparedPrompt) -> Result<PromptAdmission, Self::Error>;

    /// Commits an admitted prompt's ids, histories, entities, and render state.
    fn commit_prompt(&mut self, prompt: Self::PreparedPrompt, max_prompt_history: usize) -> Result<(), Self::Error>;
}

/// Ordering-sensitive coordinator for composer submission.
#[derive(Debug, Default, Clone, Copy)]
pub struct SubmitRuntime;

impl SubmitRuntime {
    /// Runs one submission attempt.
    ///
    /// # Errors
    ///
    /// Returns the first application effect error without running later guards
    /// or commit callbacks.
    pub fn submit<H: SubmitRuntimeHandler>(
        handler: &mut H,
        input: SubmitInput<'_, '_>,
        max_prompt_history: usize,
    ) -> Result<SubmitOutcome, H::Error> {
        let route = classify_submission(input.classification());
        match route {
            SubmissionRoute::Refused(SubmissionRefusal::InputLimit { attempted_bytes }) => {
                handler.report_input_limit(attempted_bytes)?;
                return Ok(SubmitOutcome::InputRefused);
            }
            SubmissionRoute::DirectTerminal { command } => {
                handler.submit_direct_terminal(command)?;
                return Ok(SubmitOutcome::DirectTerminal);
            }
            SubmissionRoute::SlashCommand {
                command,
                requires_prompt_credential,
            } => {
                if requires_prompt_credential && handler.ensure_prompt_credential()? == CredentialPreflight::Unavailable
                {
                    return Ok(SubmitOutcome::CredentialUnavailable);
                }
                handler.submit_slash_command(command, None, max_prompt_history)?;
                return Ok(SubmitOutcome::SlashCommand);
            }
            SubmissionRoute::EmptyDraft { .. } | SubmissionRoute::Prompt { .. } => {}
        }

        if let Some(command_start) = pending_images_prefix_end(&input)
            && let Some(command_text) = input.expanded_text.get(command_start..)
            && let Some(spec) = known_slash_command(input.slash_registry, command_text)
        {
            if requires_prompt_credential(spec, command_text)
                && handler.ensure_prompt_credential()? == CredentialPreflight::Unavailable
            {
                return Ok(SubmitOutcome::CredentialUnavailable);
            }
            let resolved_command = resolve_slash_submission(input.slash_registry, command_text, input.slash_picker);
            handler.submit_slash_command(
                resolved_command,
                input.expanded_text.get(..command_start),
                max_prompt_history,
            )?;
            return Ok(SubmitOutcome::SlashCommand);
        }

        if trim_submission_whitespace(input.expanded_text).is_empty() {
            if !input.pending_images.is_empty() {
                if handler.ensure_prompt_credential()? == CredentialPreflight::Unavailable {
                    return Ok(SubmitOutcome::CredentialUnavailable);
                }
                if handler.enqueue_image_only_prompt()? == PromptAdmission::Rejected {
                    return Ok(SubmitOutcome::PromptRejected);
                }
                handler.commit_image_only_prompt()?;
                return Ok(SubmitOutcome::ImageOnlyPrompt);
            }
            if handler.submit_paused_queue_unchanged()? == PausedQueueSubmission::Submitted {
                handler.begin_idle_submitted_prompt_transition();
                return Ok(SubmitOutcome::PausedQueueSubmitted);
            }
            handler.clear_empty_draft();
            return Ok(SubmitOutcome::EmptyDraftCleared);
        }

        let mut prepared = handler.prepare_prompt(input.expanded_text)?;
        if handler.ensure_prompt_credential()? == CredentialPreflight::Unavailable {
            return Ok(SubmitOutcome::CredentialUnavailable);
        }
        if handler.enqueue_prompt(&mut prepared)? == PromptAdmission::Rejected {
            return Ok(SubmitOutcome::PromptRejected);
        }
        handler.commit_prompt(prepared, max_prompt_history)?;
        Ok(SubmitOutcome::PromptAccepted)
    }
}

/// Returns the direct terminal command only when `!` is the literal first byte.
#[must_use]
fn direct_command(expanded: &str) -> Option<&str> {
    expanded.strip_prefix('!')
}

/// Size refusal precedes every route. Direct terminal routing precedes slash
/// and blank handling. Slash routing uses only left-trimmed text, while prompts
/// retain their original boundary whitespace.
#[must_use]
pub fn classify_submission<'draft>(draft: SubmissionDraft<'draft, '_>) -> SubmissionRoute<'draft> {
    let expanded_len = draft.expanded_len.unwrap_or(usize::MAX);
    if expanded_len > draft.max_input_len {
        return SubmissionRoute::Refused(SubmissionRefusal::InputLimit {
            attempted_bytes: expanded_len,
        });
    }

    if draft.direct_terminal_available
        && let Some(command) = direct_command(draft.expanded_text)
    {
        return SubmissionRoute::DirectTerminal { command };
    }

    let left_trimmed = trim_start_submission_whitespace(draft.expanded_text);
    let resolved = resolve_slash_submission(draft.slash_registry, left_trimmed, draft.slash_picker);
    if let Some(spec) = known_slash_command(draft.slash_registry, resolved) {
        return SubmissionRoute::SlashCommand {
            command: resolved,
            requires_prompt_credential: requires_prompt_credential(spec, resolved),
        };
    }
    if should_route_unknown_slash_command(resolved, draft.slash_picker) {
        return SubmissionRoute::SlashCommand {
            command: resolved,
            requires_prompt_credential: false,
        };
    }

    if trim_submission_whitespace(draft.expanded_text).is_empty() {
        return SubmissionRoute::EmptyDraft {
            has_pending_images: draft.has_pending_images,
        };
    }

    SubmissionRoute::Prompt {
        text: draft.expanded_text,
    }
}

fn resolve_slash_submission<'draft>(
    registry: SlashRegistry<'_>,
    text: &'draft str,
    picker: SlashPicker,
) -> &'draft str {
    let SlashPicker::Active {
        visible_completion_count,
        selected_index,
        ..
    } = picker
    else {
        return text;
    };
    if visible_completion_count == 0 {
        return text;
    }
    let count = slash_completion_count(registry, text);
    if count == 0 {
        return text;
    }
    nth_slash_completion(registry, text, selected_index % count).unwrap_or(text)
}

fn pending_images_prefix_end(input: &SubmitInput<'_, '_>) -> Option<usize> {
    let mut index = input
        .expanded_text
        .as_bytes()
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(input.expanded_text.len());
    let mut saw_placeholder = false;

    while let Some(span) = projected_image_token_at(input, index) {
        saw_placeholder = true;
        index = span.end();
        while input
            .expanded_text
            .as_bytes()
            .get(index)
            .is_some_and(u8::is_ascii_whitespace)
        {
            index += 1;
        }
    }
    saw_placeholder.then_some(index)
}

fn projected_image_token_at(
    input: &SubmitInput<'_, '_>,
    expanded_start: usize,
) -> Option<trogonai_harness_types::Span> {
    for &token in input.image_tokens {
        if !image_token_is_placed_in(input.raw_text, token)
            || !input.pending_images.iter().any(|image| image.id == token.id.get())
        {
            continue;
        }
        let Some(start) = input.pasted_blocks.project_offset(input.raw_text, token.span.start()) else {
            continue;
        };
        if start < expanded_start {
            continue;
        }
        if start > expanded_start {
            return None;
        }
        let end = input.pasted_blocks.project_offset(input.raw_text, token.span.end())?;
        return trogonai_harness_types::Span::new(start, end);
    }
    None
}

fn known_slash_command<'specs>(registry: SlashRegistry<'specs>, text: &str) -> Option<&'specs SlashSpec> {
    if !text.starts_with('/') {
        return None;
    }
    let command_end = text
        .bytes()
        .position(|byte| byte.is_ascii_whitespace())
        .unwrap_or(text.len());
    registry.lookup(&text[..command_end])
}

fn should_route_unknown_slash_command(text: &str, picker: SlashPicker) -> bool {
    if !text.starts_with('/') {
        return false;
    }
    let command_end = text
        .bytes()
        .position(|byte| matches!(byte, b' ' | b'\t' | b'\r' | b'\n'))
        .unwrap_or(text.len());
    if command_end != text.len() || text[1..command_end].contains('/') {
        return false;
    }
    matches!(picker, SlashPicker::Active { candidate_count: 0, .. })
}

fn requires_prompt_credential(spec: &SlashSpec, submission: &str) -> bool {
    if !spec.requires_prompt_credential {
        return false;
    }
    if spec.kind != SlashKind::Model {
        return true;
    }
    let command_end = submission
        .bytes()
        .position(|byte| byte.is_ascii_whitespace())
        .unwrap_or(submission.len());
    !trim_submission_whitespace(&submission[command_end..]).is_empty()
}

fn trim_start_submission_whitespace(text: &str) -> &str {
    text.trim_start_matches(is_submission_whitespace)
}

fn trim_submission_whitespace(text: &str) -> &str {
    text.trim_matches(is_submission_whitespace)
}

const fn is_submission_whitespace(character: char) -> bool {
    matches!(character, ' ' | '\t' | '\r' | '\n')
}

#[cfg(test)]
mod tests;
