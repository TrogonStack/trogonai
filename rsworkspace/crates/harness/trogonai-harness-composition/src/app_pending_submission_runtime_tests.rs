use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use trogonai_harness_images::{ImageAdmission, ImageSource};
use trogonai_harness_input::SkillToken;
use trogonai_harness_types::Span;

use super::*;

struct Admission {
    discarded: Arc<Mutex<Vec<usize>>>,
}

impl Default for Admission {
    fn default() -> Self {
        Self {
            discarded: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

#[async_trait::async_trait]
impl ImageAdmission for Admission {
    async fn capture_image_attachment(
        &self,
        attachment: &mut ImageAttachment,
        _source: ImageSource<'_>,
    ) -> Result<(), trogonai_harness_images::SnapshotFailureError> {
        self.discarded.lock().expect("discarded ids").push(attachment.id);
        Ok(())
    }

    async fn discard_image_snapshots(&self, attachments: &mut [ImageAttachment]) {
        self.discarded
            .lock()
            .expect("discarded ids")
            .extend(attachments.iter().map(|image| image.id));
        for attachment in attachments {
            attachment.snapshot_path = None;
            attachment.snapshot_sha256 = None;
        }
    }

    async fn write_domain_notice(&self, _notice: SemanticNotice) {}
}

struct Effects {
    available: bool,
    held: bool,
    release_count: usize,
    next_turn: TurnId,
    adoption_failures_remaining: usize,
    adoption_count: usize,
    finalization_count: usize,
    finalization_error: bool,
    notice_count: usize,
    credential_checks: usize,
    skill_refresh: PendingSkillRefresh,
    skill_refresh_checks: usize,
    queued_turn_id: Option<TurnId>,
    active_turn_id: Option<TurnId>,
    delete_count: usize,
    cancel_count: usize,
    transcript_requests: usize,
    footer_requests: usize,
    enqueue_compaction_count: usize,
    auth_cancelled: usize,
    history_claimed: bool,
    discarded_images: usize,
}

impl Default for Effects {
    fn default() -> Self {
        Self {
            available: true,
            held: true,
            release_count: 0,
            next_turn: TurnId::new(501),
            adoption_failures_remaining: 0,
            adoption_count: 0,
            finalization_count: 0,
            finalization_error: false,
            notice_count: 0,
            credential_checks: 0,
            skill_refresh: PendingSkillRefresh::Current,
            skill_refresh_checks: 0,
            queued_turn_id: None,
            active_turn_id: None,
            delete_count: 0,
            cancel_count: 0,
            transcript_requests: 0,
            footer_requests: 0,
            enqueue_compaction_count: 0,
            auth_cancelled: 0,
            history_claimed: false,
            discarded_images: 0,
        }
    }
}

impl PendingSubmissionEffects for Effects {
    type Error = &'static str;

    fn pending_install_available(&self) -> bool {
        self.available
    }

    fn try_hold_turn_start(&mut self) -> bool {
        if !self.available {
            return false;
        }
        self.held = true;
        true
    }

    fn release_turn_start_hold(&mut self) {
        if !self.held {
            return;
        }
        self.held = false;
        self.release_count += 1;
    }

    fn next_turn_id(&mut self) -> TurnId {
        self.next_turn
    }

    fn adopt_pending_user_prompt(&mut self, _: &PendingPromptDraft) -> Result<(), Self::Error> {
        if self.adoption_failures_remaining > 0 {
            self.adoption_failures_remaining -= 1;
            return Err("InjectedAdoptionFailure");
        }
        self.adoption_count += 1;
        Ok(())
    }

    fn finalize_pending_submission(&mut self, draft: &PendingPromptDraft) -> Result<(), Self::Error> {
        self.finalization_count += 1;
        if self.finalization_error {
            return Err("InjectedFinalizationFailure");
        }
        self.queued_turn_id = Some(draft.turn_id);
        Ok(())
    }

    fn collect_pending_prompt_credential(&mut self) -> Result<CredentialReadiness, Self::Error> {
        self.credential_checks += 1;
        Ok(CredentialReadiness::Current)
    }

    fn collect_pending_skill_refresh(
        &mut self,
        pending: &mut PendingSubmission,
    ) -> Result<PendingSkillRefresh, Self::Error> {
        self.skill_refresh_checks += 1;
        if pending.skill_refresh_generation.is_none() {
            pending.skill_refresh_generation = Some(1);
        }
        Ok(self.skill_refresh)
    }

    fn record_accepted_input(&mut self, _: &str) {}

    fn write_domain_notice(&mut self, _: SemanticNotice) -> Result<(), Self::Error> {
        self.notice_count += 1;
        Ok(())
    }

    fn request_transcript_render(&mut self) {
        self.transcript_requests += 1;
    }

    fn request_footer_render(&mut self) {
        self.footer_requests += 1;
    }

    fn claim_pending_image_snapshots_for_history(&mut self, _: &[ImageAttachment]) -> bool {
        self.history_claimed
    }

    async fn discard_image_snapshots(&mut self, images: &mut [ImageAttachment]) {
        self.discarded_images += images.len();
        for image in images {
            image.snapshot_path = None;
            image.snapshot_sha256 = None;
        }
    }

    fn delete_queued_prompt(&mut self, turn_id: TurnId, _: &[ImageAttachment]) -> bool {
        if self.queued_turn_id != Some(turn_id) {
            return false;
        }
        self.queued_turn_id = None;
        self.delete_count += 1;
        true
    }

    fn active_turn_id(&self) -> Option<TurnId> {
        self.active_turn_id
    }

    fn request_worker_cancel(&mut self) {
        self.cancel_count += 1;
    }

    fn clear_queued_prompts(&mut self, _: &[ImageAttachment]) {}

    fn clear_queued_prompts_for_session_transition(&mut self, _: TurnId, _: &[ImageAttachment]) {}

    fn cancel_prompt_credential_refresh(&mut self) {
        self.auth_cancelled += 1;
    }

    fn cancel_provider_preparation(&mut self) {}

    fn has_context_to_compact(&self) -> bool {
        true
    }

    fn begin_compaction_activity(&mut self) -> Option<CompactionOperationId> {
        Some(CompactionOperationId::from_raw(9))
    }

    fn enqueue_context_compaction(&mut self, _: CompactionOperationId) -> Result<bool, Self::Error> {
        self.enqueue_compaction_count += 1;
        Ok(true)
    }
}

fn pending_state(turn_id: TurnId, prompt: &str) -> State {
    let draft = build_pending_prompt_draft(turn_id, prompt, &[], &[]).expect("valid pending draft");
    State {
        pending: Some(PendingSubmission::new(draft)),
        ..State::default()
    }
}

fn admission() -> Admission {
    Admission::default()
}

#[test]
fn post_commit_adoption_failure_keeps_one_retryable_owner_and_hold() {
    let tracer = Tracer::disabled();
    let admission = admission();
    let mut submission = pending_state(TurnId::new(501), "visible prompt");
    let mut effects = Effects {
        adoption_failures_remaining: 1,
        ..Effects::default()
    };

    AppPendingSubmissionRuntime::note_committed_frame(&mut submission, &mut effects, &tracer);
    assert_eq!(
        submission.pending.as_ref().unwrap().phase(),
        PendingPhase::AwaitingAdoption
    );
    assert!(effects.held);
    assert_eq!(effects.adoption_count, 0);
    assert_eq!(effects.finalization_count, 0);

    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);
    assert_eq!(submission.pending.as_ref().unwrap().phase(), PendingPhase::Queued);
    assert!(!effects.held);
    assert_eq!(effects.release_count, 1);
    assert_eq!(effects.adoption_count, 1);
    assert_eq!(effects.finalization_count, 1);

    assert_eq!(
        AppPendingSubmissionRuntime::accept_presented_prompt(&mut submission, TurnId::new(999)),
        Err(AcceptPresentedPromptError::TurnIdMismatch)
    );
    assert!(submission.pending.is_some());
    AppPendingSubmissionRuntime::accept_presented_prompt(&mut submission, TurnId::new(501))
        .expect("presented prompt accepted");
    assert!(submission.pending.is_none());
    assert_eq!(effects.release_count, 1);
}

#[test]
fn pending_submission_waits_for_skill_catalog_generation_before_queueing() {
    let tracer = Tracer::disabled();
    let admission = admission();
    let mut submission = pending_state(TurnId::new(502), "visible prompt");
    let mut effects = Effects {
        skill_refresh: PendingSkillRefresh::Pending,
        ..Effects::default()
    };

    AppPendingSubmissionRuntime::note_committed_frame(&mut submission, &mut effects, &tracer);
    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);
    assert_eq!(submission.pending.as_ref().unwrap().phase(), PendingPhase::Adopted);
    assert!(effects.held);
    assert_eq!(effects.credential_checks, 1);
    assert_eq!(effects.finalization_count, 0);
    assert_eq!(submission.pending.as_ref().unwrap().skill_refresh_generation, Some(1));

    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);
    assert_eq!(effects.credential_checks, 1);

    effects.skill_refresh = PendingSkillRefresh::Current;
    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);
    assert_eq!(submission.pending.as_ref().unwrap().phase(), PendingPhase::Queued);
    assert!(!effects.held);
    assert_eq!(effects.credential_checks, 1);
    assert_eq!(effects.finalization_count, 1);
}

#[test]
fn post_ack_finalization_failure_leaves_notice_and_consumes_pending_owner() {
    let tracer = Tracer::disabled();
    let admission = admission();
    let mut submission = pending_state(TurnId::new(777), "visible prompt");
    let mut effects = Effects {
        finalization_error: true,
        ..Effects::default()
    };

    AppPendingSubmissionRuntime::note_committed_frame(&mut submission, &mut effects, &tracer);
    assert_eq!(submission.pending.as_ref().unwrap().phase(), PendingPhase::Adopted);
    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);

    assert!(submission.pending.is_none());
    assert!(!effects.held);
    assert_eq!(effects.release_count, 1);
    assert_eq!(effects.adoption_count, 1);
    assert_eq!(effects.finalization_count, 1);
    assert_eq!(effects.notice_count, 1);
}

#[test]
fn ctrl_c_cancels_pending_ownership_from_every_pre_worker_phase() {
    let tracer = Tracer::disabled();
    let admission = admission();

    let mut awaiting_frame = pending_state(TurnId::new(801), "visible prompt");
    let mut effects = Effects::default();
    assert!(AppPendingSubmissionRuntime::cancel_pending_submission(
        &mut awaiting_frame,
        &mut effects,
        &tracer,
        &admission
    ));
    assert!(awaiting_frame.pending.is_none());
    assert_eq!(effects.release_count, 1);

    let mut awaiting_adoption = pending_state(TurnId::new(802), "visible prompt");
    let mut effects = Effects {
        adoption_failures_remaining: 1,
        ..Effects::default()
    };
    AppPendingSubmissionRuntime::note_committed_frame(&mut awaiting_adoption, &mut effects, &tracer);
    assert_eq!(
        awaiting_adoption.pending.as_ref().unwrap().phase(),
        PendingPhase::AwaitingAdoption
    );
    assert!(AppPendingSubmissionRuntime::cancel_pending_submission(
        &mut awaiting_adoption,
        &mut effects,
        &tracer,
        &admission
    ));
    assert!(awaiting_adoption.pending.is_none());
    assert_eq!(effects.release_count, 1);
    assert!(effects.transcript_requests > 0);
    assert!(effects.footer_requests > 0);

    let mut adopted = pending_state(TurnId::new(803), "visible prompt");
    let mut effects = Effects::default();
    AppPendingSubmissionRuntime::note_committed_frame(&mut adopted, &mut effects, &tracer);
    assert_eq!(adopted.pending.as_ref().unwrap().phase(), PendingPhase::Adopted);
    assert!(AppPendingSubmissionRuntime::cancel_pending_submission(
        &mut adopted,
        &mut effects,
        &tracer,
        &admission
    ));
    assert!(adopted.pending.is_none());
    assert_eq!(effects.release_count, 1);

    let mut queued = pending_state(TurnId::new(804), "visible prompt");
    let mut effects = Effects::default();
    AppPendingSubmissionRuntime::note_committed_frame(&mut queued, &mut effects, &tracer);
    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut queued, &mut effects, &tracer, &admission);
    assert_eq!(queued.pending.as_ref().unwrap().phase(), PendingPhase::Queued);
    assert_eq!(effects.queued_turn_id, Some(TurnId::new(804)));
    assert!(AppPendingSubmissionRuntime::cancel_pending_submission(
        &mut queued,
        &mut effects,
        &tracer,
        &admission
    ));
    assert!(queued.pending.is_none());
    assert_eq!(effects.queued_turn_id, None);
    assert_eq!(effects.delete_count, 1);
    assert_eq!(effects.release_count, 1);
}

#[test]
fn ctrl_c_requests_cancellation_after_the_pending_turn_leaves_the_queue() {
    let tracer = Tracer::disabled();
    let admission = admission();
    let mut submission = pending_state(TurnId::new(805), "visible prompt");
    let mut effects = Effects::default();

    AppPendingSubmissionRuntime::note_committed_frame(&mut submission, &mut effects, &tracer);
    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);
    effects.queued_turn_id = None;
    effects.active_turn_id = Some(TurnId::new(805));

    assert!(AppPendingSubmissionRuntime::cancel_pending_submission(
        &mut submission,
        &mut effects,
        &tracer,
        &admission
    ));
    assert_eq!(effects.cancel_count, 1);
    assert!(submission.pending.is_some());
    AppPendingSubmissionRuntime::accept_presented_prompt(&mut submission, TurnId::new(805))
        .expect("presented prompt accepted");
    assert!(submission.pending.is_none());
    assert_eq!(effects.release_count, 1);
}

#[test]
fn pending_cleanup_discards_snapshots_until_history_claims_them() {
    let tracer = Tracer::disabled();
    let admission = admission();
    let images = [ImageAttachment {
        id: 1,
        path: "/tmp/original.png".into(),
        media_type: "image/png".into(),
        snapshot_path: Some("/tmp/snapshot.png".into()),
        snapshot_sha256: Some("00".repeat(32)),
    }];
    let draft = build_pending_prompt_draft(TurnId::new(901), "visible image prompt", &images, &[])
        .expect("valid pending draft");
    let mut submission = State {
        pending: Some(PendingSubmission::new(draft)),
        ..State::default()
    };
    let mut effects = Effects::default();

    assert!(AppPendingSubmissionRuntime::cancel_pending_submission(
        &mut submission,
        &mut effects,
        &tracer,
        &admission
    ));
    assert_eq!(effects.discarded_images, 1);

    let draft = build_pending_prompt_draft(TurnId::new(902), "visible image prompt", &images, &[])
        .expect("valid pending draft");
    submission.pending = Some(PendingSubmission::new(draft));
    effects = Effects {
        finalization_error: true,
        ..Effects::default()
    };
    AppPendingSubmissionRuntime::note_committed_frame(&mut submission, &mut effects, &tracer);
    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);
    assert!(submission.pending.is_none());
    assert_eq!(effects.discarded_images, 1);

    let draft = build_pending_prompt_draft(TurnId::new(903), "visible image prompt", &images, &[])
        .expect("valid pending draft");
    submission.pending = Some(PendingSubmission::new(draft));
    effects = Effects {
        history_claimed: true,
        ..Effects::default()
    };
    AppPendingSubmissionRuntime::note_committed_frame(&mut submission, &mut effects, &tracer);
    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);
    assert!(AppPendingSubmissionRuntime::cancel_pending_submission(
        &mut submission,
        &mut effects,
        &tracer,
        &admission,
    ));
    assert_eq!(effects.discarded_images, 0);
}

#[test]
fn install_pending_submission_acquires_hold_and_requests_repaints() {
    let tracer = Tracer::disabled();
    let mut submission = State::default();
    let mut effects = Effects {
        next_turn: TurnId::new(42),
        ..Effects::default()
    };
    let skill = SkillToken::new(
        Span::new(4, 11).expect("forward span"),
        "review",
        PathBuf::from("/tmp/review/SKILL.md"),
        None,
    );

    let installed = AppPendingSubmissionRuntime::install_pending_submission(
        &mut submission,
        &mut effects,
        &tracer,
        "use $review",
        &[],
        &[skill],
    )
    .expect("valid turn id");

    assert_eq!(installed, PendingInstall::Installed);
    assert!(submission.pending.is_some());
    assert!(effects.held);
    assert_eq!(effects.transcript_requests, 1);
    assert_eq!(effects.footer_requests, 1);
}

#[test]
fn manual_compaction_cancellation_prevents_late_enqueue() {
    let tracer = Tracer::disabled();
    let admission = admission();
    let mut submission = State::default();
    let mut effects = Effects::default();

    AppPendingSubmissionRuntime::request_context_compaction(&mut submission, &mut effects, &tracer)
        .expect("compaction request succeeds");
    assert_eq!(effects.enqueue_compaction_count, 1);
    assert!(!submission.compaction_pending);

    submission.compaction_pending = true;
    submission.compaction_operation = Some(CompactionOperationId::from_raw(9));
    assert!(AppPendingSubmissionRuntime::cancel_pending_submission(
        &mut submission,
        &mut effects,
        &tracer,
        &admission,
    ));
    effects.enqueue_compaction_count = 0;
    AppPendingSubmissionRuntime::collect_pending_submission_facts(&mut submission, &mut effects, &tracer, &admission);
    assert_eq!(effects.enqueue_compaction_count, 0);
    assert_eq!(effects.auth_cancelled, 1);
}
