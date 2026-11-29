//! Application composition for pending prompt installation and lifecycle.
//!
//! Value types and phase transitions live in `trogonai-harness-interaction::input_submit_runtime`.

use crate::constants::INPUT_TRACE_SCOPE;
use thiserror::Error;
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_images::ImageAdmission;
use trogonai_harness_input::SkillToken;
use trogonai_harness_interaction::input_submit_runtime::{
    BuildPendingPromptDraftError, CompactionOperationId, PendingPhase, PendingPhaseError, PendingPromptDraft,
    PendingSkillRefresh, PendingSubmission, State, build_pending_prompt_draft,
};
use trogonai_harness_output::compaction_activity::{self, Feedback, Outcome};
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::{NoticeTone, SemanticNotice, TurnId};

/// Whether a pending prompt could be installed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingInstall {
    /// Preconditions blocked deferred presentation.
    Unavailable,
    /// A pending turn now owns the turn-start hold.
    Installed,
}

/// Whether image snapshots survive pending cleanup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingSnapshotCleanup {
    /// Discard snapshots no other owner references.
    Discard,
    /// Composer history claimed the snapshots.
    Preserve,
}

/// Credential readiness for a pending prompt or compaction admission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialReadiness {
    /// Credential collection is still in flight.
    Pending,
    /// Current credentials are sufficient.
    Current,
    /// Credentials were rejected and auth retry is required.
    Rejected,
}

/// Failure while accepting a presented pending turn.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum AcceptPresentedPromptError {
    /// The application does not support pending submission.
    #[error("pending submission unsupported")]
    Unsupported,
    /// No pending submission is installed.
    #[error("missing pending submission")]
    Missing,
    /// The pending turn is not queued yet.
    #[error("invalid pending phase")]
    InvalidPhase,
    /// The presented turn id does not match the pending draft.
    #[error("pending turn id mismatch")]
    TurnIdMismatch,
}

/// Application effects around pending submission state.
#[allow(
    async_fn_in_trait,
    reason = "the pending-submission effect contract intentionally exposes async snapshot cleanup"
)]
pub trait PendingSubmissionEffects {
    /// Failure returned by an application-owned effect.
    type Error: std::fmt::Display;

    /// Whether deferred presentation may begin now.
    fn pending_install_available(&self) -> bool;

    /// Acquires the worker turn-start hold.
    fn try_hold_turn_start(&mut self) -> bool;

    /// Releases the worker turn-start hold when the pending owner drops it.
    fn release_turn_start_hold(&mut self);

    /// Allocates the next turn id for a newly installed pending prompt.
    fn next_turn_id(&mut self) -> TurnId;

    /// Draws the pending prompt card into the transcript.
    fn adopt_pending_user_prompt(&mut self, draft: &PendingPromptDraft) -> Result<(), Self::Error>;

    /// Finalizes credential, context, and queue admission for an adopted prompt.
    fn finalize_pending_submission(&mut self, draft: &PendingPromptDraft) -> Result<(), Self::Error>;

    /// Waits for saved runtime configuration before admitting an idle prompt.
    fn collect_pending_runtime_refresh(&mut self, _pending: &PendingSubmission) -> Result<bool, Self::Error> {
        Ok(true)
    }

    /// Collects prompt credentials while a pending turn waits to queue.
    fn collect_pending_prompt_credential(&mut self) -> Result<CredentialReadiness, Self::Error>;

    /// Ensures prompt credentials without the pending-specific collector.
    fn ensure_prompt_credential(&mut self) -> Result<bool, Self::Error> {
        Ok(true)
    }

    /// Waits for the skill catalog generation observed at install time.
    fn collect_pending_skill_refresh(
        &mut self,
        pending: &mut PendingSubmission,
    ) -> Result<PendingSkillRefresh, Self::Error>;

    /// Records accepted composer text into durable input history.
    fn record_accepted_input(&mut self, text: &str);

    /// Writes one semantic notice.
    fn write_domain_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;

    /// Requests a transcript repaint.
    fn request_transcript_render(&mut self);

    /// Requests a footer repaint.
    fn request_footer_render(&mut self);

    /// Transfers pending image snapshots into composer recall history.
    fn claim_pending_image_snapshots_for_history(&mut self, images: &[ImageAttachment]) -> bool;

    /// Discards image snapshots owned only by the pending draft.
    async fn discard_image_snapshots(&mut self, images: &mut [ImageAttachment]);

    /// Removes one queued prompt, retaining snapshots still referenced elsewhere.
    fn delete_queued_prompt(&mut self, turn_id: TurnId, retained_images: &[ImageAttachment]) -> bool;

    /// Active turn id while a queued prompt is running.
    fn active_turn_id(&self) -> Option<TurnId>;

    /// Requests cancellation of the active turn.
    fn request_worker_cancel(&mut self);

    /// Clears every queued prompt.
    fn clear_queued_prompts(&mut self, retained_images: &[ImageAttachment]);

    /// Clears queued prompts during a session transition, retaining one turn.
    fn clear_queued_prompts_for_session_transition(&mut self, turn_id: TurnId, retained_images: &[ImageAttachment]);

    /// Cancels in-flight prompt credential refresh.
    fn cancel_prompt_credential_refresh(&mut self);

    /// Cancels in-flight provider preparation.
    fn cancel_provider_preparation(&mut self);

    /// Whether manual compaction has anything to compact.
    fn has_context_to_compact(&self) -> bool {
        false
    }

    /// Whether a compaction operation is already active.
    fn compaction_activity_active(&self) -> bool {
        false
    }

    /// Begins one manual compaction activity and returns its identity.
    fn begin_compaction_activity(&mut self) -> Option<CompactionOperationId> {
        None
    }

    /// Rejects a compaction attempt with a terminal outcome.
    fn reject_compaction_activity(&mut self, _outcome: Outcome) {}

    /// Settles one compaction activity.
    fn settle_compaction_activity(&mut self, operation: CompactionOperationId, feedback: Feedback) {
        let _ = (operation, feedback);
    }

    /// Enqueues context compaction after credentials admit it.
    fn enqueue_context_compaction(&mut self, operation: CompactionOperationId) -> Result<bool, Self::Error> {
        let _ = operation;
        Ok(false)
    }
}

/// Cross-subsystem runtime for pending prompt orchestration.
#[derive(Debug, Default, Clone, Copy)]
pub struct AppPendingSubmissionRuntime;

impl AppPendingSubmissionRuntime {
    /// Installs one pending prompt when deferred presentation is available.
    ///
    /// # Errors
    ///
    /// Returns [`BuildPendingPromptDraftError`] when the allocated turn id is
    /// zero. The turn-start hold is released before the error escapes.
    pub fn install_pending_submission<E: PendingSubmissionEffects>(
        submission: &mut State,
        effects: &mut E,
        tracer: &Tracer,
        prompt: &str,
        images: &[ImageAttachment],
        skill_tokens: &[SkillToken],
    ) -> Result<PendingInstall, BuildPendingPromptDraftError> {
        if !effects.pending_install_available() || submission.pending.is_some() {
            return Ok(PendingInstall::Unavailable);
        }
        if !effects.try_hold_turn_start() {
            return Ok(PendingInstall::Unavailable);
        }
        let turn_id = effects.next_turn_id();
        let draft = match build_pending_prompt_draft(turn_id, prompt, images, skill_tokens) {
            Ok(draft) => draft,
            Err(error) => {
                effects.release_turn_start_hold();
                return Err(error);
            }
        };
        trace_log!(
            tracer,
            INPUT_TRACE_SCOPE,
            "pending_prompt_installed turn_id={} prompt_bytes={} images={} skill_spans={}",
            draft.turn_id.get(),
            draft.prompt.len(),
            draft.images.len(),
            draft.skill_display_spans.len()
        );
        submission.pending = Some(PendingSubmission::new(draft));
        effects.request_transcript_render();
        effects.request_footer_render();
        Ok(PendingInstall::Installed)
    }

    /// Advances adoption after the pending prompt frame commits.
    pub fn note_committed_frame<E: PendingSubmissionEffects>(submission: &mut State, effects: &mut E, tracer: &Tracer) {
        let Some(pending) = submission.pending.as_mut() else {
            return;
        };
        if !pending.mark_frame_committed() {
            return;
        }
        trace_log!(
            tracer,
            INPUT_TRACE_SCOPE,
            "pending_prompt_frame_committed turn_id={}",
            pending.draft.turn_id.get()
        );
        if let Err(error) = adopt_pending_submission(submission, effects, tracer) {
            trace_log!(
                tracer,
                INPUT_TRACE_SCOPE,
                "pending_prompt_adoption_retry turn_id={} err={}",
                submission
                    .pending
                    .as_ref()
                    .map(|pending| pending.draft.turn_id.get())
                    .unwrap_or(0),
                error_name(&error)
            );
        }
    }

    /// Collects pending lifecycle facts and manual compaction admission.
    pub fn collect_pending_submission_facts<E: PendingSubmissionEffects>(
        submission: &mut State,
        effects: &mut E,
        tracer: &Tracer,
        admission: &dyn ImageAdmission,
    ) {
        collect_context_compaction(submission, effects, tracer);
        let Some(pending) = submission.pending.as_mut() else {
            return;
        };
        if pending.phase() == PendingPhase::AwaitingAdoption
            && adopt_pending_submission(submission, effects, tracer).is_err()
        {
            return;
        }
        let Some(pending) = submission.pending.as_mut() else {
            return;
        };
        if pending.phase() != PendingPhase::Adopted {
            return;
        }
        match effects.collect_pending_runtime_refresh(pending) {
            Ok(false) => return,
            Ok(true) => {}
            Err(error) => {
                finish_pending_submission_failure(submission, effects, tracer, admission, error);
                return;
            }
        }
        if !pending.credential_admitted {
            if let Err(error) = admit_pending_credentials(submission, effects, tracer) {
                finish_pending_submission_failure(submission, effects, tracer, admission, error);
                return;
            }
            if submission
                .pending
                .as_ref()
                .is_some_and(|pending| !pending.credential_admitted)
            {
                return;
            }
        }
        let Some(pending) = submission.pending.as_mut() else {
            return;
        };
        match effects.collect_pending_skill_refresh(pending) {
            Ok(PendingSkillRefresh::Pending) => return,
            Ok(PendingSkillRefresh::Current) => {}
            Err(error) => {
                finish_pending_submission_failure(submission, effects, tracer, admission, error);
                return;
            }
        }
        let Some(pending) = submission.pending.as_ref() else {
            return;
        };
        if !pending.draft.prompt.is_empty() && pending.draft.images.is_empty() {
            effects.record_accepted_input(&pending.draft.prompt);
        }
        let Some(pending) = submission.pending.as_ref() else {
            return;
        };
        let draft = pending.draft.clone();
        if let Err(error) = effects.finalize_pending_submission(&draft) {
            finish_pending_submission_failure(submission, effects, tracer, admission, error);
            return;
        }
        let Some(pending) = submission.pending.as_mut() else {
            // Finalize already enqueued; do not leave the turn-start hold latched
            // or the worker waits forever on a prompt it cannot take.
            effects.release_turn_start_hold();
            return;
        };
        if !pending.mark_queued() {
            trace_log!(
                tracer,
                INPUT_TRACE_SCOPE,
                "pending_prompt_queue_phase_invalid turn_id={} phase={}",
                pending.draft.turn_id.get(),
                pending_phase_label(pending.phase())
            );
            effects.release_turn_start_hold();
            return;
        }
        effects.release_turn_start_hold();
        trace_log!(
            tracer,
            INPUT_TRACE_SCOPE,
            "pending_prompt_queued turn_id={}",
            pending.draft.turn_id.get()
        );
    }

    /// Clears a queued pending turn after the worker begins presenting it.
    ///
    /// # Errors
    ///
    /// Returns [`AcceptPresentedPromptError`] when no queued pending turn
    /// matches `turn_id`.
    pub fn accept_presented_prompt(submission: &mut State, turn_id: TurnId) -> Result<(), AcceptPresentedPromptError> {
        let pending = submission.pending.as_ref().ok_or(AcceptPresentedPromptError::Missing)?;
        if pending.phase() != PendingPhase::Queued {
            return Err(AcceptPresentedPromptError::InvalidPhase);
        }
        if pending.draft.turn_id != turn_id {
            return Err(AcceptPresentedPromptError::TurnIdMismatch);
        }
        submission.pending = None;
        Ok(())
    }

    /// Cancels pending submission or manual compaction from ctrl-c.
    #[must_use]
    pub fn cancel_pending_submission<E: PendingSubmissionEffects>(
        submission: &mut State,
        effects: &mut E,
        tracer: &Tracer,
        admission: &dyn ImageAdmission,
    ) -> bool {
        if submission.compaction_pending {
            clear_context_compaction(submission, effects, tracer, "cancelled");
            effects.request_footer_render();
            return true;
        }
        let Some(pending) = submission.pending.as_ref() else {
            return false;
        };
        if pending.phase() == PendingPhase::Queued {
            let turn_id = pending.draft.turn_id;
            let retained_images = if transfer_pending_image_snapshots_to_composer_history(submission, effects) {
                pending.draft.images.as_slice()
            } else {
                &[]
            };
            if !effects.delete_queued_prompt(turn_id, retained_images) {
                if effects.active_turn_id() == Some(turn_id) {
                    effects.request_worker_cancel();
                    trace_log!(
                        tracer,
                        INPUT_TRACE_SCOPE,
                        "pending_prompt_active_cancel_requested turn_id={}",
                        turn_id.get()
                    );
                    effects.request_footer_render();
                    return true;
                }
                trace_log!(
                    tracer,
                    INPUT_TRACE_SCOPE,
                    "pending_prompt_cancel_missed turn_id={} phase={}",
                    turn_id.get(),
                    pending_phase_label(pending.phase())
                );
                return false;
            }
        }
        Self::clear_pending_submission(submission, effects, tracer, admission, "ctrl_c_pending_submission");
        effects.request_transcript_render();
        effects.request_footer_render();
        true
    }

    /// Clears pending submission for an ordinary shutdown or explicit reset.
    pub fn clear_pending_submission<E: PendingSubmissionEffects>(
        submission: &mut State,
        effects: &mut E,
        tracer: &Tracer,
        admission: &dyn ImageAdmission,
        reason: &str,
    ) {
        clear_context_compaction(submission, effects, tracer, reason);
        let snapshot_cleanup = if transfer_pending_image_snapshots_to_composer_history(submission, effects) {
            PendingSnapshotCleanup::Preserve
        } else {
            PendingSnapshotCleanup::Discard
        };
        clear_pending_submission_with_snapshots(submission, effects, tracer, admission, reason, snapshot_cleanup);
    }

    /// Clears pending submission and queued prompts during session transition.
    pub fn clear_pending_submission_for_session_transition<E: PendingSubmissionEffects>(
        submission: &mut State,
        effects: &mut E,
        tracer: &Tracer,
        admission: &dyn ImageAdmission,
    ) {
        clear_context_compaction(submission, effects, tracer, "session_transition");
        effects.cancel_provider_preparation();
        let Some(pending) = submission.pending.as_ref() else {
            effects.clear_queued_prompts(&[]);
            return;
        };
        let history_owns_snapshots = transfer_pending_image_snapshots_to_composer_history(submission, effects);
        if pending.phase() == PendingPhase::Queued {
            let retained_images = if history_owns_snapshots {
                pending.draft.images.as_slice()
            } else {
                &[]
            };
            effects.clear_queued_prompts_for_session_transition(pending.draft.turn_id, retained_images);
            clear_pending_submission_with_snapshots(
                submission,
                effects,
                tracer,
                admission,
                "session_transition",
                PendingSnapshotCleanup::Preserve,
            );
            return;
        }
        effects.clear_queued_prompts(&[]);
        clear_pending_submission_with_snapshots(
            submission,
            effects,
            tracer,
            admission,
            "session_transition",
            if history_owns_snapshots {
                PendingSnapshotCleanup::Preserve
            } else {
                PendingSnapshotCleanup::Discard
            },
        );
    }

    /// Marks that auth completion should resume the pending prompt.
    pub const fn request_prompt_retry_after_auth(submission: &mut State) {
        submission.retry_after_auth = true;
    }

    /// Requests manual context compaction when the worker is idle.
    ///
    /// # Errors
    ///
    /// Returns the first application effect error from compaction admission.
    pub fn request_context_compaction<E: PendingSubmissionEffects>(
        submission: &mut State,
        effects: &mut E,
        tracer: &Tracer,
    ) -> Result<(), E::Error> {
        if submission.compaction_pending || effects.compaction_activity_active() {
            return Ok(());
        }
        if !effects.has_context_to_compact() {
            effects.reject_compaction_activity(Outcome::NoOp);
            return Ok(());
        }
        if submission.pending.is_some() || effects.active_turn_id().is_some() || !effects.pending_install_available() {
            effects.reject_compaction_activity(Outcome::Busy);
            return Ok(());
        }
        let Some(operation) = effects.begin_compaction_activity() else {
            return Ok(());
        };
        submission.compaction_operation = Some(operation);
        submission.compaction_pending = true;
        collect_context_compaction(submission, effects, tracer);
        if submission.compaction_pending {
            trace_log!(tracer, INPUT_TRACE_SCOPE, "manual_compaction_auth_pending");
        }
        Ok(())
    }
}

fn adopt_pending_submission<E: PendingSubmissionEffects>(
    submission: &mut State,
    effects: &mut E,
    tracer: &Tracer,
) -> Result<(), PendingPhaseError> {
    let pending = submission
        .pending
        .as_mut()
        .ok_or(PendingPhaseError::InvalidPendingPhase)?;
    if pending.phase() != PendingPhase::AwaitingAdoption {
        return Err(PendingPhaseError::InvalidPendingPhase);
    }
    let draft = pending.draft.clone();
    effects
        .adopt_pending_user_prompt(&draft)
        .map_err(|_| PendingPhaseError::InvalidPendingPhase)?;
    pending.mark_adopted()?;
    trace_log!(
        tracer,
        INPUT_TRACE_SCOPE,
        "pending_prompt_adopted turn_id={}",
        draft.turn_id.get()
    );
    Ok(())
}

fn admit_pending_credentials<E: PendingSubmissionEffects>(
    submission: &mut State,
    effects: &mut E,
    tracer: &Tracer,
) -> Result<(), E::Error> {
    let readiness = effects.collect_pending_prompt_credential()?;
    match readiness {
        CredentialReadiness::Pending => return Ok(()),
        CredentialReadiness::Current => {}
        CredentialReadiness::Rejected => {
            let turn_id = submission
                .pending
                .as_ref()
                .map(|pending| pending.draft.turn_id.get())
                .unwrap_or(0);
            if let Some(pending) = submission.pending.as_mut() {
                let _ = pending.mark_awaiting_auth();
            }
            AppPendingSubmissionRuntime::request_prompt_retry_after_auth(submission);
            trace_log!(
                tracer,
                INPUT_TRACE_SCOPE,
                "pending_prompt_awaiting_auth turn_id={turn_id}"
            );
            return Ok(());
        }
    }
    if let Some(pending) = submission.pending.as_mut() {
        pending.credential_admitted = true;
    }
    Ok(())
}

fn finish_pending_submission_failure<E: PendingSubmissionEffects>(
    submission: &mut State,
    effects: &mut E,
    tracer: &Tracer,
    admission: &dyn ImageAdmission,
    error: E::Error,
) {
    let turn_id = submission
        .pending
        .as_ref()
        .map(|pending| pending.draft.turn_id.get())
        .unwrap_or(0);
    let body = format!("failed to submit prompt after presentation ({})", error_name(&error));
    let notice = SemanticNotice::new("prompt", NoticeTone::Error, body);
    if effects.write_domain_notice(notice).is_err() {
        trace_log!(tracer, INPUT_TRACE_SCOPE, "pending prompt failure notice output failed");
    }
    trace_log!(
        tracer,
        INPUT_TRACE_SCOPE,
        "pending_prompt_finalization_failed turn_id={turn_id} err={}",
        error_name(&error)
    );
    AppPendingSubmissionRuntime::clear_pending_submission(
        submission,
        effects,
        tracer,
        admission,
        "finalization_failure",
    );
}

fn transfer_pending_image_snapshots_to_composer_history<E: PendingSubmissionEffects>(
    submission: &State,
    effects: &mut E,
) -> bool {
    let Some(pending) = submission.pending.as_ref() else {
        return false;
    };
    effects.claim_pending_image_snapshots_for_history(&pending.draft.images)
}

fn clear_pending_submission_with_snapshots<E: PendingSubmissionEffects>(
    submission: &mut State,
    effects: &mut E,
    tracer: &Tracer,
    admission: &dyn ImageAdmission,
    reason: &str,
    snapshot_cleanup: PendingSnapshotCleanup,
) {
    let Some(mut pending) = submission.pending.take() else {
        return;
    };
    if pending.owns_turn_start_hold() {
        effects.release_turn_start_hold();
    }
    if snapshot_cleanup == PendingSnapshotCleanup::Discard {
        let mut images = std::mem::take(&mut pending.draft.images);
        futures_executor::block_on(effects.discard_image_snapshots(&mut images));
        let _ = admission;
        drop(images);
    }
    trace_log!(
        tracer,
        INPUT_TRACE_SCOPE,
        "pending_prompt_cleared turn_id={} reason={} phase={}",
        pending.draft.turn_id.get(),
        reason,
        pending_phase_label(pending.phase())
    );
}

fn collect_context_compaction<E: PendingSubmissionEffects>(submission: &mut State, effects: &mut E, tracer: &Tracer) {
    if !submission.compaction_pending {
        return;
    }
    if let Err(error) = admit_context_compaction(submission, effects, tracer) {
        let feedback = if is_worker_busy(&error) {
            Feedback {
                outcome: Outcome::Busy,
                ..Feedback::default()
            }
        } else {
            compaction_activity::failure(
                compaction_activity::CompactionError::CompactionAuthenticationRejected,
                compaction_activity::Stage::Preparation,
                false,
            )
        };
        if let Some(operation) = submission.compaction_operation {
            effects.settle_compaction_activity(operation, feedback);
        }
        clear_context_compaction(submission, effects, tracer, "admission_failed");
        submission.retry_after_auth = false;
        trace_log!(
            tracer,
            INPUT_TRACE_SCOPE,
            "manual compaction admission failed err={}",
            error_name(&error)
        );
        effects.request_footer_render();
    }
}

fn admit_context_compaction<E: PendingSubmissionEffects>(
    submission: &mut State,
    effects: &mut E,
    tracer: &Tracer,
) -> Result<(), CompactionAdmissionError<E::Error>> {
    match effects.collect_pending_prompt_credential()? {
        CredentialReadiness::Pending => return Err(CompactionAdmissionError::Pending),
        CredentialReadiness::Rejected => {
            return Err(CompactionAdmissionError::Rejected);
        }
        CredentialReadiness::Current => {}
    }
    let operation = submission
        .compaction_operation
        .ok_or(CompactionAdmissionError::MissingOperation)?;
    let queued = effects.enqueue_context_compaction(operation)?;
    if !queued && let Some(operation) = submission.compaction_operation {
        effects.settle_compaction_activity(
            operation,
            Feedback {
                outcome: Outcome::Busy,
                ..Feedback::default()
            },
        );
    }
    submission.compaction_pending = false;
    submission.compaction_operation = None;
    effects.request_footer_render();
    let _ = tracer;
    Ok(())
}

fn clear_context_compaction<E: PendingSubmissionEffects>(
    submission: &mut State,
    effects: &mut E,
    tracer: &Tracer,
    reason: &str,
) {
    if !submission.compaction_pending {
        return;
    }
    if let Some(operation) = submission.compaction_operation {
        effects.settle_compaction_activity(
            operation,
            Feedback {
                outcome: Outcome::Cancelled,
                ..Feedback::default()
            },
        );
    }
    submission.compaction_pending = false;
    submission.compaction_operation = None;
    effects.cancel_prompt_credential_refresh();
    trace_log!(
        tracer,
        INPUT_TRACE_SCOPE,
        "manual compaction intent cleared reason={reason}"
    );
}

#[derive(Debug)]
enum CompactionAdmissionError<E: std::fmt::Display> {
    Pending,
    Rejected,
    MissingOperation,
    Effect(E),
}

impl<E: std::fmt::Display> From<E> for CompactionAdmissionError<E> {
    fn from(error: E) -> Self {
        Self::Effect(error)
    }
}

impl<E: std::fmt::Display> std::fmt::Display for CompactionAdmissionError<E> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Pending => f.write_str("pending"),
            Self::Rejected => f.write_str("rejected"),
            Self::MissingOperation => f.write_str("missing operation"),
            Self::Effect(error) => write!(f, "{error}"),
        }
    }
}

fn is_worker_busy<E: std::fmt::Display>(error: &CompactionAdmissionError<E>) -> bool {
    matches!(error, CompactionAdmissionError::Effect(_))
}

fn pending_phase_label(phase: PendingPhase) -> &'static str {
    match phase {
        PendingPhase::AwaitingFrame => "awaiting_frame",
        PendingPhase::AwaitingAdoption => "awaiting_adoption",
        PendingPhase::Adopted => "adopted",
        PendingPhase::AwaitingAuth => "awaiting_auth",
        PendingPhase::Queued => "queued",
    }
}

fn error_name<E: std::fmt::Display>(error: &E) -> String {
    error.to_string()
}

#[cfg(test)]
#[path = "app_pending_submission_runtime_tests.rs"]
mod tests;
