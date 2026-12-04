//! Pending prompt installation and queue admission at the application root.

use trogonai_harness_agent::prompt_queue::QueuedPrompt;
use trogonai_harness_host::Tracer;
use trogonai_harness_images::ImageAdmission;
use trogonai_harness_input::SkillToken;
use trogonai_harness_interaction::input_submit_runtime::CompactionOperationId;
use trogonai_harness_interaction::input_submit_runtime::{PendingPromptDraft, PendingSkillDisplaySpan, State};
use trogonai_harness_output::compaction_activity::OperationId;
use trogonai_harness_session::RecoveryCheckpoint;
use trogonai_harness_types::{ImageAttachment, TurnId, UserTurn};

use crate::app_pending_submission_runtime::{AppPendingSubmissionRuntime, PendingInstall, PendingSubmissionEffects};

/// Application effects for pending prompt presentation and queue admission.
pub trait SubmissionCompositionApplication: PendingSubmissionEffects {
    /// Whether project context should refresh before queueing.
    fn context_enabled(&self) -> bool;

    /// Image paths that need project context before queueing.
    fn context_targets_for_images(&self, images: &[ImageAttachment]) -> Vec<String>;

    /// Refreshes project context for the supplied image targets.
    fn refresh_project_context(&mut self, targets: &[String]) -> Result<(), Self::Error>;

    /// Records the conversation language implied by one user message.
    fn set_conversation_language_from_user_message(&mut self, prompt: &str);

    /// Snapshots one prompt into the worker queue.
    fn snapshot_prompt(
        &mut self,
        prompt: &str,
        skill_spans: &[PendingSkillDisplaySpan],
        recovery_checkpoint: Option<&RecoveryCheckpoint>,
        images: &[ImageAttachment],
        turn_id: TurnId,
        user_prompt_already_presented: bool,
    ) -> Result<QueuedPrompt, Self::Error>;

    /// Admits one interactive prompt without deferring presentation.
    fn admit_interactive_prompt(&mut self, prompt: QueuedPrompt) -> Result<(), Self::Error>;

    /// Enqueues one admitted prompt.
    fn enqueue_prompt(&mut self, prompt: QueuedPrompt) -> Result<(), Self::Error>;

    /// Synchronizes worker presentation after queue mutation.
    fn sync_worker_after_prompt_queue(&mut self);

    /// Reports that background work is active to the UI worker.
    fn report_working(&mut self);

    /// Writes one visible user prompt card.
    fn write_user_prompt_card_with_skill_spans(
        &mut self,
        user: UserTurn,
        skill_display_spans: &[PendingSkillDisplaySpan],
    ) -> Result<(), Self::Error>;
}

/// Pending submission composition at the application root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Runtime;

impl Runtime {
    /// Adopts one pending prompt into the transcript card.
    pub fn adopt_pending_user_prompt<A: SubmissionCompositionApplication>(
        app: &mut A,
        draft: &PendingPromptDraft,
    ) -> Result<(), A::Error> {
        app.write_user_prompt_card_with_skill_spans(UserTurn::new(&draft.prompt), &draft.skill_display_spans)
    }

    /// Finalizes credential, context, and queue admission for an adopted prompt.
    pub fn finalize_pending_submission<A: SubmissionCompositionApplication>(
        app: &mut A,
        draft: &PendingPromptDraft,
    ) -> Result<(), A::Error> {
        let targets = if app.context_enabled() {
            app.context_targets_for_images(&draft.images)
        } else {
            Vec::new()
        };
        app.refresh_project_context(&targets)?;
        app.set_conversation_language_from_user_message(&draft.prompt);
        let queued = app.snapshot_prompt(
            &draft.prompt,
            &draft.skill_display_spans,
            None,
            &draft.images,
            draft.turn_id,
            true,
        )?;
        app.enqueue_prompt(queued)?;
        app.sync_worker_after_prompt_queue();
        app.report_working();
        Ok(())
    }

    /// Snapshots and admits one interactive prompt without deferred presentation.
    pub fn snapshot_and_admit_interactive_prompt_with_skill_bindings<A: SubmissionCompositionApplication>(
        app: &mut A,
        prompt: &str,
        images: &[ImageAttachment],
        skill_tokens: &[SkillToken],
    ) -> Result<bool, A::Error> {
        let skill_spans: Vec<PendingSkillDisplaySpan> = skill_tokens
            .iter()
            .map(|token| PendingSkillDisplaySpan {
                span: token.span(),
                name: token.name().to_owned(),
                path: token.path().to_path_buf(),
                display_source: token.display_source(),
                owns_trailing_separator: token.owns_trailing_separator(),
            })
            .collect();
        let queued = app.snapshot_prompt(prompt, &skill_spans, None, images, TurnId::new(0), false)?;
        app.admit_interactive_prompt(queued)?;
        app.report_working();
        Ok(true)
    }

    /// Enqueues manual context compaction after credentials admit it.
    pub fn enqueue_context_compaction<A: SubmissionCompositionApplication>(
        app: &mut A,
        operation_id: OperationId,
    ) -> Result<bool, A::Error> {
        app.enqueue_context_compaction(CompactionOperationId::from_raw(operation_id.raw()))
    }

    /// Installs one pending prompt when deferred presentation is available.
    pub fn install_pending_submission<A: SubmissionCompositionApplication>(
        submission: &mut State,
        app: &mut A,
        tracer: &Tracer,
        prompt: &str,
        images: &[ImageAttachment],
        skill_tokens: &[SkillToken],
    ) -> Result<PendingInstall, trogonai_harness_interaction::input_submit_runtime::BuildPendingPromptDraftError> {
        AppPendingSubmissionRuntime::install_pending_submission(submission, app, tracer, prompt, images, skill_tokens)
    }

    /// Collects pending lifecycle facts and manual compaction admission.
    pub fn collect_pending_submission_facts<A: SubmissionCompositionApplication>(
        submission: &mut State,
        app: &mut A,
        tracer: &Tracer,
        admission: &dyn ImageAdmission,
    ) {
        AppPendingSubmissionRuntime::collect_pending_submission_facts(submission, app, tracer, admission);
    }
}
