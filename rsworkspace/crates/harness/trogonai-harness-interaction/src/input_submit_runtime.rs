//! Classifying a composer submission before application effects run.

use std::borrow::Cow;
use std::path::PathBuf;

use trogonai_harness_commands::{SlashKind, SlashRegistry, SlashSpec, nth_slash_completion, slash_completion_count};
use trogonai_harness_host::Tracer;
use trogonai_harness_images::{
    CaptureAdmission, ExtractedInlineImages, ImageAdmission, ImageIdCounter, ImagePlaceholderSpan, ImageReader,
    ImageUnreadableError, SnapshotFailureError, capture_image_attachments_for_admission, image_placeholder,
    is_whitespace, match_image_placeholder, next_shell_token_end, split_image_path_token,
};
use trogonai_harness_input::{PastedBlock, PastedBlocks, SkillToken, image_token_is_placed_in};
use trogonai_harness_skills::SkillSource;
use trogonai_harness_types::{ImageToken, TurnId, chat::ImageAttachment};
use trogonai_harness_workspace::root::WorkspaceRoot;

use crate::Runtime;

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

/// Structured draft provenance recorded after prompt admission succeeds.
#[derive(Debug, Clone, Copy)]
pub struct AcceptedDraft<'draft> {
    /// Composer text as entered, before paste expansion.
    pub text: &'draft str,
    /// Registered paste backing used by `text`.
    pub pasted_blocks: &'draft [PastedBlock],
    /// Images carried by `text`.
    pub images: &'draft [ImageAttachment],
    /// Image placeholder spans in `text`.
    pub image_tokens: &'draft [ImageToken],
    /// Skill marker spans in `text`.
    pub skill_tokens: &'draft [SkillToken],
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
///
/// [`prepare_submission`] and [`admit_prepared_submission`] provide the concrete
/// image/provenance transaction for application adapters.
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
pub fn direct_command(expanded: &str) -> Option<&str> {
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

/// Records a successfully admitted draft and clears the active composer.
///
/// This must run only after the application accepts the prompt. A refusal must
/// leave the complete composer and its entity provenance untouched.
pub fn commit_accepted_draft(
    runtime: &mut Runtime,
    tracer: &Tracer,
    max_prompt_history: usize,
    draft: AcceptedDraft<'_>,
) {
    runtime.prompts_mut().record(
        max_prompt_history,
        draft.text,
        draft.pasted_blocks,
        draft.images,
        draft.image_tokens,
        draft.skill_tokens,
    );
    runtime.resetting().clear_current(tracer);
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

/// One registered image placeholder projected onto the submitted prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageOccurrence {
    /// Bytes occupied by the placeholder before submitted-id rewriting.
    pub span: trogonai_harness_types::Span,
    /// Position of the matching attachment in the staged image list.
    pub attachment_index: usize,
    /// Attachment id named by the source placeholder.
    pub source_id: usize,
    /// Id written into the submitted prompt, or zero before mapping.
    pub submitted_id: usize,
}

/// A prompt and image list after registered placeholders have been ordered and remapped.
#[derive(Debug, PartialEq, Eq)]
pub struct SubmittedImages<'text> {
    /// Prompt text with colliding registered placeholder ids rewritten.
    pub text: Cow<'text, str>,
    /// Only referenced attachments, ordered by placeholder appearance.
    pub images: Vec<ImageAttachment>,
    /// First id not consumed by remapping, when any id changed.
    pub next_image_id: Option<usize>,
}

/// Owned provenance retained for queue review and composer recall.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AcceptedDraftProjection {
    /// Compact composer text, or submitted visual text when compaction is not
    /// possible.
    pub input: String,
    /// Paste backing that still expands `input` to the submitted bytes.
    pub pasted_blocks: PastedBlocks,
    /// Image placeholders registered in `input`.
    pub image_tokens: Vec<ImageToken>,
    /// Skill markers registered in `input`.
    pub skill_tokens: Vec<SkillToken>,
}

/// A prepared prompt whose snapshots and identifiers are not committed yet.
#[derive(Debug, PartialEq, Eq)]
pub struct PreparedSubmission {
    /// Bytes sent to the model queue.
    pub text: String,
    /// Images sent with the prompt, in placeholder order.
    pub images: Vec<ImageAttachment>,
    /// Skill bindings projected onto `text`.
    pub skill_tokens: Vec<SkillToken>,
    /// Draft representation retained by queue review and composer history.
    pub accepted_draft: AcceptedDraftProjection,
    stable_id_start: Option<usize>,
    stable_id_end: Option<usize>,
    captured_extracted_indices: Vec<usize>,
}

impl PreparedSubmission {
    /// Releases snapshots captured for inline mentions after admission refuses
    /// the prompt. Existing pending snapshots are never included in this range.
    pub async fn discard_captured(self, admission: &dyn ImageAdmission) {
        let mut images: Vec<ImageAttachment> = self
            .captured_extracted_indices
            .into_iter()
            .filter_map(|index| self.images.get(index).cloned())
            .collect();
        admission.discard_image_snapshots(&mut images).await;
    }

    /// Whether accepted durable prompt history must exclude this prompt.
    #[must_use]
    pub fn has_images(&self) -> bool {
        !self.images.is_empty()
    }
}

/// Input needed for concrete inline-image preparation.
pub struct PrepareSubmission<'input> {
    /// Composer bytes before registered paste expansion.
    pub raw_input: &'input str,
    /// Expanded bytes whose boundary whitespace is preserved for text prompts.
    pub expanded_text: &'input str,
    /// Registered paste backing.
    pub pasted_blocks: &'input PastedBlocks,
    /// Registered image placeholders.
    pub image_tokens: &'input [ImageToken],
    /// Registered skill markers.
    pub skill_tokens: &'input [SkillToken],
    /// Images already attached to the draft.
    pub pending_images: &'input [ImageAttachment],
    /// Workspace used to resolve relative inline image mentions.
    pub workspace_root: &'input WorkspaceRoot,
    /// Stable identifier the application will allocate next.
    pub next_stable_image_id: Option<usize>,
}

/// A prepared prompt.
///
/// An image admission failure the person can be told about withholds just
/// that image rather than failing preparation: the submission always reaches
/// [`Prepared`](PrepareSubmissionOutcome::Prepared), with the withheld image
/// gone from its images and a notice already sent to the person about it.
#[derive(Debug, PartialEq, Eq)]
pub enum PrepareSubmissionOutcome {
    /// Preparation and snapshot capture succeeded.
    Prepared(Box<PreparedSubmission>),
}

/// Why concrete prompt preparation could not finish.
#[derive(Debug, thiserror::Error)]
pub enum PrepareSubmissionError {
    /// Inline image extraction failed.
    #[error(transparent)]
    Extract(#[from] ImageUnreadableError),
    /// A stable image id could not be assigned coherently.
    #[error(transparent)]
    Projection(#[from] ImageProjectionError),
    /// Snapshot capture failed in a way admission does not turn into a notice.
    #[error(transparent)]
    Capture(#[from] SnapshotFailureError),
}

/// Why prepared identifier state could not be committed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PreparedCommitError {
    /// Another operation advanced the image counter after preparation.
    #[error("the image identifier sequence changed before admission committed")]
    StableImageSequenceChanged,
}

/// Queue-review, credential, and render effects around a concretely prepared
/// prompt.
pub trait PreparedSubmissionHandler {
    /// Effect failure.
    type Error;

    /// Checks prompt credentials after inline snapshots have been prepared.
    fn ensure_prompt_credential(&mut self) -> Result<CredentialPreflight, Self::Error>;

    /// Offers the exact prepared prompt and accepted-draft provenance to queue
    /// review or ordinary queue admission.
    fn enqueue_prepared(&mut self, prepared: &PreparedSubmission) -> Result<PromptAdmission, Self::Error>;

    /// Applies the post-admission frame/footer transition.
    fn apply_submitted_transition(&mut self, transition: SubmittedPromptTransition);
}

/// Failure after concrete prompt preparation.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum PreparedSubmitError<E> {
    /// An application admission effect failed.
    #[error("prompt admission failed")]
    Effect(E),
    /// Stable identifiers changed before commit.
    #[error(transparent)]
    Commit(#[from] PreparedCommitError),
}

/// Rendering requested after successful queue admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubmittedPromptTransition {
    /// Whether frame commits pause until canonical worker presentation begins.
    pub begin_deferred_frame: bool,
    /// Whether an active turn requires an immediate footer repaint.
    pub request_footer: bool,
}

/// Runs credential and queue-review admission for a prepared transaction,
/// rolling back only newly captured snapshots on every refusal or effect error.
#[allow(clippy::too_many_arguments)]
pub async fn admit_prepared_submission<H: PreparedSubmissionHandler>(
    handler: &mut H,
    admission: &dyn ImageAdmission,
    runtime: &mut Runtime,
    pending_images: &mut Vec<ImageAttachment>,
    image_ids: &mut ImageIdCounter,
    tracer: &Tracer,
    max_prompt_history: usize,
    prepared: PreparedSubmission,
    stream_active: bool,
    completed_assistant_presentation_tail: bool,
) -> Result<SubmitOutcome, PreparedSubmitError<H::Error>> {
    match handler.ensure_prompt_credential() {
        Ok(CredentialPreflight::Ready) => {}
        Ok(CredentialPreflight::Unavailable) => {
            prepared.discard_captured(admission).await;
            return Ok(SubmitOutcome::CredentialUnavailable);
        }
        Err(error) => {
            prepared.discard_captured(admission).await;
            return Err(PreparedSubmitError::Effect(error));
        }
    }
    match handler.enqueue_prepared(&prepared) {
        Ok(PromptAdmission::Accepted) => {}
        Ok(PromptAdmission::Rejected) => {
            prepared.discard_captured(admission).await;
            return Ok(SubmitOutcome::PromptRejected);
        }
        Err(error) => {
            prepared.discard_captured(admission).await;
            return Err(PreparedSubmitError::Effect(error));
        }
    }
    commit_prepared_submission(
        runtime,
        pending_images,
        image_ids,
        tracer,
        max_prompt_history,
        &prepared,
    )?;
    handler.apply_submitted_transition(submitted_prompt_transition(
        stream_active,
        completed_assistant_presentation_tail,
    ));
    Ok(SubmitOutcome::PromptAccepted)
}

/// Why image occurrence mapping could not produce a coherent prompt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ImageProjectionError {
    /// An occurrence was duplicated, out of range, overlapping, or named the wrong image.
    #[error("invalid image occurrence")]
    InvalidImageOccurrence,
    /// No further image id can be represented.
    #[error("image id overflow")]
    ImageIdOverflow,
}

/// Projects registered and newly extracted image placeholders onto effective prompt text.
///
/// Extracted placeholders are admitted only when their span, placeholder id, and attachment
/// agree.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn project_image_occurrences_for_submit(
    raw_input: &str,
    expanded_text: &str,
    trimmed_text: &str,
    effective_text: &str,
    pasted_blocks: &PastedBlocks,
    image_tokens: &[ImageToken],
    pending_images: &[ImageAttachment],
    extracted_spans: &[ImagePlaceholderSpan],
    extracted_images: &[ImageAttachment],
    has_inline_images: bool,
) -> Vec<ImageOccurrence> {
    let mut occurrences = Vec::new();
    let trim_start = if has_inline_images {
        leading_trim_len(expanded_text)
    } else {
        0
    };
    let projection_source = if has_inline_images { trimmed_text } else { expanded_text };

    for &token in image_tokens {
        if !image_token_is_placed_in(raw_input, token) {
            continue;
        }
        let Some(attachment_index) = pending_images.iter().position(|image| image.id == token.id.get()) else {
            continue;
        };
        let Some(mut span) = project_span_through_paste_expansion(raw_input, pasted_blocks, token.span) else {
            continue;
        };
        if span.start() < trim_start {
            continue;
        }
        let Some(shifted) =
            trogonai_harness_types::Span::new(span.start() - trim_start, span.end().saturating_sub(trim_start))
        else {
            continue;
        };
        span = shifted;
        if span.end() > projection_source.len() {
            continue;
        }
        if has_inline_images {
            let Some(projected) = project_span_through_inline_image_extraction(projection_source, effective_text, span)
            else {
                continue;
            };
            span = projected;
        }
        append_image_occurrence_sorted(
            &mut occurrences,
            ImageOccurrence {
                span,
                attachment_index,
                source_id: token.id.get(),
                submitted_id: 0,
            },
        );
    }

    for (index, span) in extracted_spans.iter().copied().enumerate() {
        let Some(image) = extracted_images.get(index) else {
            continue;
        };
        if span.id != image.id {
            continue;
        }
        let Some(found) = match_image_placeholder(effective_text, span.start) else {
            continue;
        };
        if found.id != span.id || span.start.checked_add(found.length) != Some(span.end) {
            continue;
        }
        let Some(projected_span) = trogonai_harness_types::Span::new(span.start, span.end) else {
            continue;
        };
        append_image_occurrence_sorted(
            &mut occurrences,
            ImageOccurrence {
                span: projected_span,
                attachment_index: pending_images.len() + index,
                source_id: span.id,
                submitted_id: 0,
            },
        );
    }
    occurrences
}

/// Orders staged images by placeholder appearance and remaps ids that collide with literals.
///
/// Unreferenced staged images are dropped from the returned list. Each attachment can be
/// consumed by exactly one occurrence.
///
/// # Errors
///
/// Returns [`ImageProjectionError::InvalidImageOccurrence`] for incoherent spans or attachment
/// references, and [`ImageProjectionError::ImageIdOverflow`] when remapping exhausts `usize`.
pub fn map_submitted_images<'text>(
    text: &'text str,
    images: Vec<ImageAttachment>,
    occurrences: &mut [ImageOccurrence],
    first_remapped_id: usize,
) -> Result<SubmittedImages<'text>, ImageProjectionError> {
    if images.is_empty() {
        return Ok(SubmittedImages {
            text: Cow::Borrowed(text),
            images,
            next_image_id: None,
        });
    }

    let mut available: Vec<Option<ImageAttachment>> = images.into_iter().map(Some).collect();
    let mut ordered = Vec::with_capacity(available.len());
    let mut remapped_id = first_remapped_id;
    let mut ids_changed = false;

    for occurrence_index in 0..occurrences.len() {
        let occurrence = occurrences[occurrence_index];
        let Some(slot) = available.get_mut(occurrence.attachment_index) else {
            return Err(ImageProjectionError::InvalidImageOccurrence);
        };
        let Some(mut image) = slot.take() else {
            return Err(ImageProjectionError::InvalidImageOccurrence);
        };
        if image.id != occurrence.source_id {
            return Err(ImageProjectionError::InvalidImageOccurrence);
        }
        if literal_image_id_used(text, occurrences, image.id) {
            remapped_id = next_remapped_image_id(text, occurrences, remapped_id)?;
            image.id = remapped_id;
            remapped_id = remapped_id
                .checked_add(1)
                .ok_or(ImageProjectionError::ImageIdOverflow)?;
            ids_changed = true;
        }
        occurrences[occurrence_index].submitted_id = image.id;
        ordered.push(image);
    }

    if !ids_changed {
        return Ok(SubmittedImages {
            text: Cow::Borrowed(text),
            images: ordered,
            next_image_id: None,
        });
    }

    let mut output = String::with_capacity(text.len());
    let mut cursor = 0;
    for occurrence in occurrences.iter() {
        if occurrence.span.start() < cursor || occurrence.span.end() > text.len() {
            return Err(ImageProjectionError::InvalidImageOccurrence);
        }
        let Some(prefix) = text.get(cursor..occurrence.span.start()) else {
            return Err(ImageProjectionError::InvalidImageOccurrence);
        };
        output.push_str(prefix);
        output.push_str(&image_placeholder(occurrence.submitted_id));
        cursor = occurrence.span.end();
    }
    let Some(suffix) = text.get(cursor..) else {
        return Err(ImageProjectionError::InvalidImageOccurrence);
    };
    output.push_str(suffix);

    Ok(SubmittedImages {
        text: Cow::Owned(output),
        images: ordered,
        next_image_id: Some(remapped_id),
    })
}

/// Projects selected skill bindings through paste expansion, inline-image extraction, and
/// submitted-image id rewriting.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn project_skill_tokens_for_submit(
    raw_input: &str,
    expanded_text: &str,
    trimmed_text: &str,
    effective_text: &str,
    final_text: &str,
    pasted_blocks: &PastedBlocks,
    skill_tokens: &[SkillToken],
    has_inline_images: bool,
    image_occurrences: &[ImageOccurrence],
) -> Vec<SkillToken> {
    let mut projected = Vec::new();
    let trim_start = if has_inline_images {
        leading_trim_len(expanded_text)
    } else {
        0
    };
    let projection_source = if has_inline_images { trimmed_text } else { expanded_text };

    for token in skill_tokens {
        if token.name().is_empty() || token.path().as_os_str().is_empty() {
            continue;
        }
        let Some(mut span) = project_span_through_paste_expansion(raw_input, pasted_blocks, token.span()) else {
            continue;
        };
        if span.start() < trim_start {
            continue;
        }
        let Some(shifted) =
            trogonai_harness_types::Span::new(span.start() - trim_start, span.end().saturating_sub(trim_start))
        else {
            continue;
        };
        span = shifted;
        if span.end() > projection_source.len() {
            continue;
        }
        if has_inline_images {
            let Some(extracted) = project_span_through_inline_image_extraction(projection_source, effective_text, span)
            else {
                continue;
            };
            span = extracted;
        }
        let Some(final_span) = project_span_through_submitted_images(effective_text, image_occurrences, span) else {
            continue;
        };
        if skill_marker_at(final_text, final_span.start(), token.name()) != Some(final_span) {
            continue;
        }
        let mut submitted = SkillToken::new(final_span, token.name(), token.path(), token.display_source());
        if token.owns_trailing_separator() {
            submitted = submitted.owning_trailing_separator();
        }
        projected.push(submitted);
    }
    projected
}

/// Extracts inline image mentions, assigns stable ids before capture, snapshots
/// only the extracted images, and builds the queue/review transaction.
///
/// Existing pending images and composer entities are borrowed throughout. A
/// rejection or error therefore leaves the draft unchanged.
pub async fn prepare_submission(
    reader: &ImageReader,
    admission: &dyn ImageAdmission,
    input: PrepareSubmission<'_>,
) -> Result<PrepareSubmissionOutcome, PrepareSubmissionError> {
    let first_extracted_id = first_available_image_id(input.pending_images)?;
    let trimmed = trim_submission_whitespace(input.expanded_text);
    let mut extracted = reader
        .extract_inline_image_attachments(input.workspace_root, trimmed, first_extracted_id)
        .await?;
    let stable = assign_stable_extracted_image_ids(&mut extracted, input.pending_images, input.next_stable_image_id)?;
    match capture_image_attachments_for_admission(admission, &mut extracted.images).await? {
        CaptureAdmission::Captured | CaptureAdmission::PartiallyWithheld => {}
        CaptureAdmission::Rejected => {
            unreachable!("a batch capture withholds the bad images rather than rejecting outright")
        }
    }

    let has_inline_images = !extracted.images.is_empty();
    let effective_text = if has_inline_images {
        extracted.text.as_str()
    } else {
        input.expanded_text
    };
    let mut staged_images = Vec::with_capacity(input.pending_images.len() + extracted.images.len());
    staged_images.extend(input.pending_images.iter().cloned());
    staged_images.extend(extracted.images.iter().cloned());
    let mut occurrences = project_image_occurrences_for_submit(
        input.raw_input,
        input.expanded_text,
        trimmed,
        effective_text,
        input.pasted_blocks,
        input.image_tokens,
        input.pending_images,
        &extracted.image_spans,
        &extracted.images,
        has_inline_images,
    );
    let submitted = match map_submitted_images(
        effective_text,
        staged_images,
        &mut occurrences,
        input.next_stable_image_id.unwrap_or(1),
    ) {
        Ok(submitted) => submitted,
        Err(error) => {
            admission.discard_image_snapshots(&mut extracted.images).await;
            return Err(error.into());
        }
    };
    let projected_skills = project_skill_tokens_for_submit(
        input.raw_input,
        input.expanded_text,
        trimmed,
        effective_text,
        &submitted.text,
        input.pasted_blocks,
        input.skill_tokens,
        has_inline_images,
        &occurrences,
    );
    let accepted_draft = prepare_accepted_draft_projection(
        input.raw_input,
        input.expanded_text,
        effective_text,
        &submitted.text,
        input.pasted_blocks,
        input.image_tokens,
        input.skill_tokens,
        &projected_skills,
        &occurrences,
        has_inline_images,
    );
    let captured_extracted_indices = occurrences
        .iter()
        .enumerate()
        .filter_map(|(index, occurrence)| (occurrence.attachment_index >= input.pending_images.len()).then_some(index))
        .collect();
    let stable_id_start = stable
        .start
        .or_else(|| submitted.next_image_id.map(|_| input.next_stable_image_id.unwrap_or(1)));
    let stable_id_end = submitted.next_image_id.or(stable.end);

    Ok(PrepareSubmissionOutcome::Prepared(Box::new(PreparedSubmission {
        text: submitted.text.into_owned(),
        images: submitted.images,
        skill_tokens: projected_skills,
        accepted_draft,
        stable_id_start,
        stable_id_end,
        captured_extracted_indices,
    })))
}

#[derive(Debug, Clone, Copy)]
struct StableImageReservation {
    start: Option<usize>,
    end: Option<usize>,
}

fn first_available_image_id(images: &[ImageAttachment]) -> Result<usize, ImageProjectionError> {
    images
        .iter()
        .map(|image| image.id)
        .max()
        .unwrap_or(0)
        .checked_add(1)
        .ok_or(ImageProjectionError::ImageIdOverflow)
}

fn assign_stable_extracted_image_ids(
    extracted: &mut ExtractedInlineImages,
    pending_images: &[ImageAttachment],
    first_stable_id: Option<usize>,
) -> Result<StableImageReservation, ImageProjectionError> {
    if extracted.images.is_empty() || first_stable_id.is_none() {
        return Ok(StableImageReservation { start: None, end: None });
    }
    let start = first_stable_id.expect("checked above");
    if start == 0 {
        return Err(ImageProjectionError::ImageIdOverflow);
    }
    let end = start
        .checked_add(extracted.images.len())
        .ok_or(ImageProjectionError::ImageIdOverflow)?;
    if (start..end).any(|id| pending_images.iter().any(|image| image.id == id)) {
        return Err(ImageProjectionError::InvalidImageOccurrence);
    }
    if extracted.image_spans.len() != extracted.images.len() {
        return Err(ImageProjectionError::InvalidImageOccurrence);
    }
    if extracted
        .images
        .iter()
        .enumerate()
        .all(|(index, image)| image.id == start + index)
    {
        return Ok(StableImageReservation {
            start: Some(start),
            end: Some(end),
        });
    }

    let mut rewritten = String::with_capacity(extracted.text.len());
    let mut cursor = 0;
    let mut stable_spans = Vec::with_capacity(extracted.image_spans.len());
    for (index, source_span) in extracted.image_spans.iter().enumerate() {
        let image = &extracted.images[index];
        if source_span.start < cursor || source_span.end > extracted.text.len() || source_span.id != image.id {
            return Err(ImageProjectionError::InvalidImageOccurrence);
        }
        let found = match_image_placeholder(&extracted.text, source_span.start)
            .ok_or(ImageProjectionError::InvalidImageOccurrence)?;
        if found.id != source_span.id || source_span.start.checked_add(found.length) != Some(source_span.end) {
            return Err(ImageProjectionError::InvalidImageOccurrence);
        }
        rewritten.push_str(
            extracted
                .text
                .get(cursor..source_span.start)
                .ok_or(ImageProjectionError::InvalidImageOccurrence)?,
        );
        let placeholder = image_placeholder(start + index);
        let remapped_start = rewritten.len();
        rewritten.push_str(&placeholder);
        stable_spans.push(ImagePlaceholderSpan {
            start: remapped_start,
            end: rewritten.len(),
            id: start + index,
        });
        cursor = source_span.end;
    }
    rewritten.push_str(
        extracted
            .text
            .get(cursor..)
            .ok_or(ImageProjectionError::InvalidImageOccurrence)?,
    );
    extracted.text = rewritten;
    extracted.image_spans = stable_spans;
    for (index, image) in extracted.images.iter_mut().enumerate() {
        image.id = start + index;
    }
    Ok(StableImageReservation {
        start: Some(start),
        end: Some(end),
    })
}

#[allow(clippy::too_many_arguments)]
fn prepare_accepted_draft_projection(
    raw_input: &str,
    expanded_text: &str,
    effective_text: &str,
    visual_text: &str,
    pasted_blocks: &PastedBlocks,
    raw_image_tokens: &[ImageToken],
    raw_skill_tokens: &[SkillToken],
    projected_skill_tokens: &[SkillToken],
    image_occurrences: &[ImageOccurrence],
    has_extracted_images: bool,
) -> AcceptedDraftProjection {
    let submitted_image_tokens = submitted_image_tokens(effective_text, image_occurrences);
    let compact_available = !pasted_blocks.is_empty()
        && !has_extracted_images
        && expanded_text == visual_text
        && pasted_blocks.expand(raw_input) == visual_text
        && raw_image_tokens
            .iter()
            .map(|token| token.id.get())
            .eq(submitted_image_tokens.iter().map(|token| token.id.get()))
        && same_skill_sources(raw_skill_tokens, projected_skill_tokens);
    if compact_available {
        return AcceptedDraftProjection {
            input: raw_input.to_owned(),
            pasted_blocks: pasted_blocks.clone(),
            image_tokens: raw_image_tokens.to_vec(),
            skill_tokens: raw_skill_tokens.to_vec(),
        };
    }
    AcceptedDraftProjection {
        input: visual_text.to_owned(),
        pasted_blocks: PastedBlocks::new(),
        image_tokens: submitted_image_tokens,
        skill_tokens: projected_skill_tokens.to_vec(),
    }
}

fn submitted_image_tokens(text: &str, occurrences: &[ImageOccurrence]) -> Vec<ImageToken> {
    occurrences
        .iter()
        .filter_map(|occurrence| {
            let start = project_offset_through_submitted_images(text, occurrences, occurrence.span.start())?;
            let end = start.checked_add(image_placeholder(occurrence.submitted_id).len())?;
            Some(ImageToken {
                span: trogonai_harness_types::Span::new(start, end)?,
                id: trogonai_harness_types::ImageId::new(occurrence.submitted_id),
            })
        })
        .collect()
}

fn same_skill_sources(raw: &[SkillToken], submitted: &[SkillToken]) -> bool {
    raw.len() == submitted.len()
        && raw.iter().zip(submitted).all(|(raw, submitted)| {
            raw.name() == submitted.name()
                && raw.path() == submitted.path()
                && raw.display_source() == submitted.display_source()
                && raw.owns_trailing_separator() == submitted.owns_trailing_separator()
        })
}

/// Commits stable ids, composer recall provenance, image release, and composer
/// clearing after queue admission succeeds.
pub fn commit_prepared_submission(
    runtime: &mut Runtime,
    pending_images: &mut Vec<ImageAttachment>,
    image_ids: &mut ImageIdCounter,
    tracer: &Tracer,
    max_prompt_history: usize,
    prepared: &PreparedSubmission,
) -> Result<(), PreparedCommitError> {
    if let Some(start) = prepared.stable_id_start
        && image_ids.peek() != Some(start)
    {
        return Err(PreparedCommitError::StableImageSequenceChanged);
    }
    if let Some(end) = prepared.stable_id_end {
        while image_ids.peek().is_some_and(|next| next < end) {
            image_ids.allocate();
        }
    }
    runtime.prompts_mut().record(
        max_prompt_history,
        &prepared.accepted_draft.input,
        prepared.accepted_draft.pasted_blocks.blocks(),
        &prepared.images,
        &prepared.accepted_draft.image_tokens,
        &prepared.accepted_draft.skill_tokens,
    );
    pending_images.clear();
    runtime.resetting().clear_current(tracer);
    Ok(())
}

/// Chooses post-admission rendering from worker and pacer state.
#[must_use]
pub const fn submitted_prompt_transition(
    stream_active: bool,
    completed_assistant_presentation_tail: bool,
) -> SubmittedPromptTransition {
    SubmittedPromptTransition {
        begin_deferred_frame: !stream_active || completed_assistant_presentation_tail,
        request_footer: stream_active,
    }
}

fn append_image_occurrence_sorted(occurrences: &mut Vec<ImageOccurrence>, occurrence: ImageOccurrence) {
    let index = occurrences.partition_point(|current| current.span.start() <= occurrence.span.start());
    occurrences.insert(index, occurrence);
}

fn project_span_through_paste_expansion(
    raw_input: &str,
    pasted_blocks: &PastedBlocks,
    span: trogonai_harness_types::Span,
) -> Option<trogonai_harness_types::Span> {
    if span.end() > raw_input.len() {
        return None;
    }
    let start = pasted_blocks.project_offset(raw_input, span.start())?;
    let end = pasted_blocks.project_offset(raw_input, span.end())?;
    trogonai_harness_types::Span::new(start, end)
}

fn leading_trim_len(text: &str) -> usize {
    text.as_bytes()
        .iter()
        .position(|byte| !is_whitespace(*byte))
        .unwrap_or(text.len())
}

fn project_span_through_inline_image_extraction(
    source: &str,
    extracted_text: &str,
    span: trogonai_harness_types::Span,
) -> Option<trogonai_harness_types::Span> {
    if span.end() > source.len() {
        return None;
    }
    let start = project_offset_through_inline_image_extraction(source, extracted_text, span.start())?;
    let end = project_offset_through_inline_image_extraction(source, extracted_text, span.end())?;
    trogonai_harness_types::Span::new(start, end)
}

fn project_offset_through_inline_image_extraction(
    source: &str,
    extracted_text: &str,
    source_offset: usize,
) -> Option<usize> {
    if source_offset > source.len() {
        return None;
    }

    let mut input_position = 0;
    let mut written = 0;
    loop {
        while source
            .as_bytes()
            .get(input_position)
            .is_some_and(|byte| is_whitespace(*byte))
        {
            input_position += 1;
        }
        if input_position >= source.len() {
            break;
        }

        let token_start = input_position;
        let token_end = next_shell_token_end(source, token_start);
        let raw = source.get(token_start..token_end)?;
        input_position = token_end;
        let output_start = preserved_token_start(extracted_text, written, raw);
        if token_start <= source_offset && source_offset <= token_end {
            return output_start?.checked_add(source_offset - token_start);
        }

        if let Some(start) = output_start {
            written = start.checked_add(raw.len())?;
        } else {
            let image_token = split_image_path_token(raw)?;
            let replacement_start = written.checked_add(usize::from(written > 0))?;
            let replacement = match_image_placeholder(extracted_text, replacement_start)?;
            let suffix_start = replacement_start.checked_add(replacement.length)?;
            let suffix_end = suffix_start.checked_add(image_token.suffix.len())?;
            if extracted_text.get(suffix_start..suffix_end)? != image_token.suffix {
                return None;
            }
            written = suffix_end;
        }
    }
    (source_offset == source.len()).then_some(extracted_text.len())
}

fn preserved_token_start(output: &str, written: usize, raw: &str) -> Option<usize> {
    if raw.is_empty() || written > output.len() {
        return None;
    }
    let mut start = written;
    if written > 0 {
        if output.as_bytes().get(start) != Some(&b' ') {
            return None;
        }
        start += 1;
    }
    let end = start.checked_add(raw.len())?;
    if output.get(start..end)? != raw {
        return None;
    }
    if end < output.len() && output.as_bytes().get(end) != Some(&b' ') {
        return None;
    }
    Some(start)
}

fn literal_image_id_used(text: &str, occurrences: &[ImageOccurrence], id: usize) -> bool {
    let mut index = 0;
    while index < text.len() {
        let Some(found) = match_image_placeholder(text, index) else {
            index += 1;
            continue;
        };
        let Some(end) = index.checked_add(found.length) else {
            return false;
        };
        let registered = occurrences.iter().any(|occurrence| {
            occurrence.span.start() == index && occurrence.span.end() == end && occurrence.source_id == found.id
        });
        if !registered && found.id == id {
            return true;
        }
        index = end;
    }
    false
}

fn next_remapped_image_id(
    text: &str,
    occurrences: &[ImageOccurrence],
    first_candidate: usize,
) -> Result<usize, ImageProjectionError> {
    let mut candidate = first_candidate;
    while literal_image_id_used(text, occurrences, candidate) {
        candidate = candidate.checked_add(1).ok_or(ImageProjectionError::ImageIdOverflow)?;
    }
    Ok(candidate)
}

fn project_span_through_submitted_images(
    text: &str,
    occurrences: &[ImageOccurrence],
    span: trogonai_harness_types::Span,
) -> Option<trogonai_harness_types::Span> {
    if span.end() > text.len() {
        return None;
    }
    let start = project_offset_through_submitted_images(text, occurrences, span.start())?;
    let end = project_offset_through_submitted_images(text, occurrences, span.end())?;
    trogonai_harness_types::Span::new(start, end)
}

fn project_offset_through_submitted_images(
    text: &str,
    occurrences: &[ImageOccurrence],
    source_offset: usize,
) -> Option<usize> {
    if source_offset > text.len() {
        return None;
    }
    let mut source_cursor: usize = 0;
    let mut output_cursor: usize = 0;
    for occurrence in occurrences {
        if occurrence.span.start() < source_cursor || occurrence.span.end() > text.len() || occurrence.submitted_id == 0
        {
            return None;
        }
        if source_offset < occurrence.span.start() {
            return output_cursor.checked_add(source_offset - source_cursor);
        }
        output_cursor = output_cursor.checked_add(occurrence.span.start() - source_cursor)?;
        if source_offset < occurrence.span.end() {
            return (source_offset == occurrence.span.start()).then_some(output_cursor);
        }
        output_cursor = output_cursor.checked_add(image_placeholder(occurrence.submitted_id).len())?;
        source_cursor = occurrence.span.end();
    }
    output_cursor.checked_add(source_offset - source_cursor)
}

fn skill_marker_at(text: &str, start: usize, name: &str) -> Option<trogonai_harness_types::Span> {
    if text.as_bytes().get(start) != Some(&b'$') {
        return None;
    }
    let end = start.checked_add(1)?.checked_add(name.len())?;
    if text.get(start + 1..end)? != name {
        return None;
    }
    if text
        .as_bytes()
        .get(end)
        .is_some_and(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    {
        return None;
    }
    trogonai_harness_types::Span::new(start, end)
}

#[cfg(test)]
mod tests;
