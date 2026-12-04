use std::time::Duration;

use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::lifecycle::TurnPresentationOutcome;
use trogonai_harness_types::recovery::{
    Attempt, ModelRecoveryCause, PausedRecovery, RetryProgress, RouteRecoveryStatus,
};

use super::{
    EnqueueRefusedError, ImageAttachment, InteractiveAdmissionSnapshot, ModelId, ModelRecoveryAction,
    PermissionSnapshot, QueueReviewReason, QueuedPrompt, RouteRecoveryKind, SnapshotDiscarder, ToolLifecycleEvent,
    Tracer, TurnFinished, TurnId, WorkerEvent, WorkerRuntime, recovery_continuation_admission,
};
use crate::prompt_queue::{PromptRoute, QueuedPromptDraft};
use async_trait::async_trait;
use std::sync::{Arc, Mutex};
use trogonai_harness_permissions::SessionGrants;

use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::history::AssistantHistoryTurn;
use trogonai_harness_types::question::QuestionBatchEntry;

use super::{
    ActivePromptSnapshotOwnership, HistoryTurn, PermissionAskRefusedError, PermissionCommit,
    PermissionCommitFailedError, PermissionObserver, PermissionRequest, PermissionSubmissionResult, PromptAnswer,
    PromptResponse, QuestionPromptSource, SessionGrant,
};
use crate::worker_state::FinalizationFailure;
use std::num::{NonZeroU64, NonZeroUsize};
use trogonai_harness_session::{
    DurableBytes, ProviderAttempts, RecoveryCheckpointDisposition, RecoveryToolState, TurnAuthority,
};
use trogonai_harness_types::ProviderId;
use trogonai_harness_types::execution::ExecutionMemory;

#[derive(Debug, Default)]
struct Recorder {
    discarded: Mutex<Vec<String>>,
}

impl Recorder {
    fn taken(&self) -> Vec<String> {
        self.discarded
            .lock()
            .expect("no test panics while holding this")
            .clone()
    }
}

impl SnapshotDiscarder for Recorder {
    fn discard(&self, path: &str) {
        self.discarded
            .lock()
            .expect("no test panics while holding this")
            .push(path.to_owned());
    }
}

fn permission() -> PermissionSnapshot {
    PermissionSnapshot {
        mode: PermissionMode::Auto,
    }
}

fn route() -> PromptRoute {
    PromptRoute {
        model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
        authorization: Credential::new("secret").expect("a non-empty credential").into(),
        credential_source: None,
    }
}

fn prompt(text: &str) -> QueuedPrompt {
    QueuedPrompt::new(text, route(), permission())
}

fn image(id: usize, snapshot: &str) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/read/from/{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: Some(snapshot.to_owned()),
        snapshot_sha256: None,
    }
}

fn waiting_for_connectivity() -> WorkerEvent {
    WorkerEvent::RouteRecoveryStatus(Box::new(RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(
        RetryProgress {
            attempt: Attempt::new(1, 3),
            cause: ModelRecoveryCause::SystemResumed,
            action: ModelRecoveryAction::WaitingForConnectivity,
            delay: Duration::from_secs(0),
            deadline: None,
            diagnostic: None,
        },
    ))))
}

fn retrying() -> WorkerEvent {
    WorkerEvent::RouteRecoveryStatus(Box::new(RouteRecoveryStatus::new(RouteRecoveryKind::AutoRetry(
        RetryProgress {
            attempt: Attempt::new(2, 3),
            cause: ModelRecoveryCause::NetworkInterrupted,
            action: ModelRecoveryAction::RetryingRequest,
            delay: Duration::from_secs(0),
            deadline: None,
            diagnostic: None,
        },
    ))))
}

fn terminally_paused() -> WorkerEvent {
    WorkerEvent::RouteRecoveryStatus(Box::new(RouteRecoveryStatus::new(
        RouteRecoveryKind::TerminalProviderError(PausedRecovery {
            attempt: Attempt::new(3, 3),
            cause: ModelRecoveryCause::ProviderUnavailable,
            action: None,
            diagnostic: None,
        }),
    )))
}

#[test]
fn a_continuation_needs_an_idle_or_terminally_paused_worker_and_an_empty_queue() {
    assert!(recovery_continuation_admission(false, 0, false));
    assert!(!recovery_continuation_admission(true, 0, false));
    assert!(recovery_continuation_admission(true, 0, true));
    assert!(!recovery_continuation_admission(false, 1, true));
}

#[test]
fn a_queued_prompt_comes_back_out_with_the_event_that_draws_it() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    let turn = runtime
        .enqueue_prompt(prompt("what is this"), &tracer)
        .expect("an open runtime accepts a prompt");
    assert_eq!(runtime.queued_prompt_count(), 1);

    let taken = runtime.try_take_next_prompt(&tracer).expect("a prompt is waiting");
    assert_eq!(taken.turn_id, turn);
    assert_eq!(taken.prompt, "what is this");
    assert_eq!(runtime.active_turn_id(), Some(turn));
    assert!(runtime.is_processing());

    let batch = runtime.take_event_batch();
    assert_eq!(batch.events.len(), 1);
    assert!(matches!(batch.events[0], WorkerEvent::BeginPrompt(_)));
}

#[test]
fn a_turn_nobody_named_is_given_a_number() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    let first = runtime
        .enqueue_prompt(prompt("one"), &tracer)
        .expect("an open runtime accepts a prompt");
    let second = runtime
        .enqueue_prompt(prompt("two"), &tracer)
        .expect("an open runtime accepts a prompt");
    assert_ne!(first, second);
    assert_ne!(first.get(), 0);
}

#[test]
fn a_turn_that_was_already_named_keeps_its_number() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    let mut queued = prompt("resumed");
    queued.turn_id = TurnId::new(41);
    let turn = runtime
        .enqueue_prompt(queued, &tracer)
        .expect("an open runtime accepts a prompt");
    assert_eq!(turn, TurnId::new(41));
}

#[test]
fn a_queue_held_for_review_starts_nothing() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("wait for me"), &tracer)
        .expect("an open runtime accepts a prompt");
    assert!(runtime.begin_queue_review(QueueReviewReason::Manual, &tracer));
    assert!(runtime.try_take_next_prompt(&tracer).is_none());
    assert!(runtime.queue_preview().paused, "a paused queue says so");

    assert!(runtime.resume_queue_review(&tracer));
    assert!(runtime.try_take_next_prompt(&tracer).is_some());
}

#[test]
fn there_is_nothing_to_review_in_an_empty_queue() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    assert!(!runtime.begin_queue_review(QueueReviewReason::Manual, &tracer));
    assert!(runtime.queue_review_reason().is_none());
    assert!(!runtime.resume_queue_review(&tracer));
}

#[test]
fn a_cancel_upgrades_a_review_a_person_had_started() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("hold on"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.begin_queue_review(QueueReviewReason::Manual, &tracer);
    assert!(runtime.request_cancel_with_queue_review(&tracer));
    assert_eq!(runtime.queue_review_reason(), Some(QueueReviewReason::PostCancel));
    assert!(runtime.signals().is_cancel_requested());
}

#[test]
fn a_person_who_started_a_review_does_not_undo_a_cancel() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("hold on"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.request_cancel_with_queue_review(&tracer);
    runtime.begin_queue_review(QueueReviewReason::Manual, &tracer);
    assert_eq!(runtime.queue_review_reason(), Some(QueueReviewReason::PostCancel));
}

#[test]
fn a_hold_is_only_taken_when_nothing_is_running_or_waiting() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    assert!(runtime.try_hold_turn_start(&tracer));
    assert!(!runtime.try_hold_turn_start(&tracer));

    runtime
        .enqueue_prompt(prompt("blocked"), &tracer)
        .expect("an open runtime accepts a prompt");
    assert!(runtime.try_take_next_prompt(&tracer).is_none());

    runtime.release_turn_start_hold(&tracer);
    assert!(runtime.try_take_next_prompt(&tracer).is_some());
    assert!(!runtime.try_hold_turn_start(&tracer));
}

#[test]
fn a_stopped_runtime_takes_nothing_further() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("first"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.request_stop();
    assert_eq!(
        runtime.enqueue_prompt(prompt("second"), &tracer),
        Err(EnqueueRefusedError::Stopped)
    );
    assert!(runtime.try_take_next_prompt(&tracer).is_none());
    assert_eq!(
        runtime.interactive_admission_snapshot(),
        InteractiveAdmissionSnapshot::Stopped
    );
}

#[test]
fn a_turn_that_could_not_be_finished_off_closes_the_queue_for_good() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    let failure = FinalizationFailure {
        turn_id: TurnId::new(7),
        outcome: TurnPresentationOutcome::Interrupted,
    };
    runtime.latch_finalization_failure(failure, &tracer);
    runtime.latch_finalization_failure(
        FinalizationFailure {
            turn_id: TurnId::new(9),
            outcome: TurnPresentationOutcome::Completed,
        },
        &tracer,
    );
    assert_eq!(
        runtime.interactive_admission_snapshot(),
        InteractiveAdmissionSnapshot::FinalizationFailed(failure)
    );
    assert_eq!(
        runtime.enqueue_prompt(prompt("anything"), &tracer),
        Err(EnqueueRefusedError::FinalizationFailed)
    );
}

#[test]
fn a_continuation_will_not_queue_behind_other_work() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("already waiting"), &tracer)
        .expect("an open runtime accepts a prompt");

    let mut continuation = prompt("carry on");
    continuation.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint: checkpoint(),
        source_already_presented: false,
    });
    assert_eq!(
        runtime.enqueue_prompt(continuation, &tracer),
        Err(EnqueueRefusedError::RecoveryBusy)
    );
}

#[test]
fn a_continuation_queues_against_a_turn_that_has_published_its_pause() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("the paused turn"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.try_take_next_prompt(&tracer).expect("a prompt is waiting");
    runtime.push_event(terminally_paused());

    let mut continuation = prompt("carry on");
    continuation.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint: checkpoint(),
        source_already_presented: false,
    });
    assert!(runtime.enqueue_prompt(continuation, &tracer).is_ok());
}

#[test]
fn a_resumed_turn_is_not_drawn_as_a_new_prompt() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    let mut continuation = prompt("carry on");
    continuation.recovery = Some(crate::prompt_queue::QueuedRecovery {
        checkpoint: checkpoint(),
        source_already_presented: true,
    });
    runtime
        .enqueue_prompt(continuation, &tracer)
        .expect("an idle runtime accepts a continuation");
    runtime.try_take_next_prompt(&tracer).expect("a prompt is waiting");
    assert!(runtime.take_event_batch().events.is_empty());
}

#[test]
fn connectivity_wait_follows_what_the_turn_reported() {
    let mut runtime = WorkerRuntime::new();
    let signals = runtime.signals();

    runtime.push_event(waiting_for_connectivity());
    assert!(signals.is_connectivity_wait_active());

    runtime.push_event(retrying());
    assert!(!signals.is_connectivity_wait_active());

    runtime.push_event(waiting_for_connectivity());
    runtime.push_event(WorkerEvent::ClearRouteRecoveryStatus);
    assert!(!signals.is_connectivity_wait_active());
}

#[test]
fn a_finished_turn_is_no_longer_waiting_on_the_network() {
    let mut runtime = WorkerRuntime::new();
    let signals = runtime.signals();
    runtime.push_event(waiting_for_connectivity());
    runtime.push_turn_finished(TurnFinished {
        turn: TurnId::new(3),
        outcome: TurnPresentationOutcome::Completed,
    });
    assert!(!signals.is_connectivity_wait_active());
    let batch = runtime.take_event_batch();
    assert!(matches!(
        batch.events[1],
        WorkerEvent::ToolLifecycle(ref event)
            if matches!(**event, ToolLifecycleEvent::TurnFinished(_))
    ));
}

#[test]
fn starting_a_turn_forgets_what_the_last_one_was_told() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    let signals = runtime.signals();
    signals.request_recovery_pause();
    assert!(signals.is_cancel_requested());

    runtime
        .enqueue_prompt(prompt("a fresh start"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.try_take_next_prompt(&tracer).expect("a prompt is waiting");
    assert!(!signals.is_cancel_requested());
    assert!(!signals.is_recovery_pause_requested());
}

#[test]
fn events_pushed_to_the_front_are_drawn_first() {
    let mut runtime = WorkerRuntime::new();
    runtime.push_event(WorkerEvent::ApiStatusText("second".to_owned()));
    runtime.prepend_events(vec![WorkerEvent::ApiStatusText("first".to_owned())]);
    let batch = runtime.take_event_batch();
    let WorkerEvent::ApiStatusText(ref first) = batch.events[0] else {
        panic!("the prepended event comes first")
    };
    assert_eq!(first, "first");
}

#[test]
fn a_deleted_draft_lets_go_of_the_snapshot_nothing_else_holds() {
    let tracer = Tracer::disabled();
    let recorder = Recorder::default();
    let mut runtime = WorkerRuntime::new();
    let mut queued = prompt("look at this");
    queued.images = vec![image(1, "/snap/one.png"), image(2, "/snap/two.png")];
    let turn = runtime
        .enqueue_prompt(queued, &tracer)
        .expect("an open runtime accepts a prompt");

    assert!(runtime.delete_queued_prompt_draft(turn, &[image(2, "/snap/two.png")], &recorder, &tracer,));
    assert_eq!(recorder.taken().as_slice(), ["/snap/one.png"]);
    assert_eq!(runtime.queued_prompt_count(), 0);
}

#[test]
fn deleting_a_turn_that_is_not_waiting_changes_nothing() {
    let tracer = Tracer::disabled();
    let recorder = Recorder::default();
    let mut runtime = WorkerRuntime::new();
    assert!(!runtime.delete_queued_prompt_draft(TurnId::new(9), &[], &recorder, &tracer));
}

#[test]
fn an_edited_draft_replaces_what_was_queued() {
    let tracer = Tracer::disabled();
    let recorder = Recorder::default();
    let mut runtime = WorkerRuntime::new();
    let turn = runtime
        .enqueue_prompt(prompt("frist draft"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.begin_queue_review(QueueReviewReason::Manual, &tracer);

    let mut draft = runtime.queued_prompt_drafts().remove(0);
    draft.prompt = "first draft".to_owned();
    assert!(
        runtime
            .replace_queued_prompt_drafts(&[draft], &recorder, &tracer)
            .expect("nothing about the images changed")
    );
    assert_eq!(runtime.queued_prompt_drafts()[0].prompt, "first draft");
    assert_eq!(runtime.queued_prompt_drafts()[0].turn_id, turn);
}

#[test]
fn drafts_are_not_accepted_while_the_queue_is_running() {
    let tracer = Tracer::disabled();
    let recorder = Recorder::default();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("running"), &tracer)
        .expect("an open runtime accepts a prompt");
    let draft = runtime.queued_prompt_drafts().remove(0);
    assert!(
        !runtime
            .replace_queued_prompt_drafts(&[draft], &recorder, &tracer)
            .expect("nothing about the images changed")
    );
}

#[test]
fn a_batch_naming_a_turn_twice_is_refused_whole() {
    let tracer = Tracer::disabled();
    let recorder = Recorder::default();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("original"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.begin_queue_review(QueueReviewReason::Manual, &tracer);

    let draft = runtime.queued_prompt_drafts().remove(0);
    let mut second = draft.clone();
    second.prompt = "a different edit".to_owned();
    assert!(
        !runtime
            .replace_queued_prompt_drafts(&[draft, second], &recorder, &tracer)
            .expect("nothing about the images changed")
    );
    assert_eq!(runtime.queued_prompt_drafts()[0].prompt, "original");
}

#[test]
fn a_batch_naming_a_turn_that_left_the_queue_is_refused_whole() {
    let tracer = Tracer::disabled();
    let recorder = Recorder::default();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("still here"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.begin_queue_review(QueueReviewReason::Manual, &tracer);

    let mut stale = QueuedPromptDraft {
        turn_id: TurnId::new(404),
        ..runtime.queued_prompt_drafts().remove(0)
    };
    stale.prompt = "a turn that is gone".to_owned();
    assert!(
        !runtime
            .replace_queued_prompt_drafts(&[stale], &recorder, &tracer)
            .expect("nothing about the images changed")
    );
    assert_eq!(runtime.queued_prompt_drafts()[0].prompt, "still here");
}

#[test]
fn clearing_the_queue_lets_go_of_every_snapshot_and_ends_the_review() {
    let tracer = Tracer::disabled();
    let recorder = Recorder::default();
    let mut runtime = WorkerRuntime::new();
    let mut queued = prompt("look at this");
    queued.images = vec![image(1, "/snap/one.png")];
    runtime
        .enqueue_prompt(queued, &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.begin_queue_review(QueueReviewReason::Manual, &tracer);

    runtime.clear_queued_prompts(&[], &recorder, &tracer);
    assert_eq!(recorder.taken().as_slice(), ["/snap/one.png"]);
    assert_eq!(runtime.queued_prompt_count(), 0);
    assert!(runtime.queue_review_reason().is_none());
    assert_eq!(runtime.queue_preview(), super::QueuePreview::default());
}

#[test]
fn changing_the_model_reaches_everything_still_waiting() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("one"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime
        .enqueue_prompt(prompt("two"), &tracer)
        .expect("an open runtime accepts a prompt");

    let next = ModelId::new("anthropic/claude-haiku-4-5").expect("a well-formed model id");
    runtime.sync_queued_prompt_model(&next);
    runtime.sync_queued_prompt_fast_mode(true);
    runtime.sync_queued_prompt_permission_snapshot(PermissionSnapshot {
        mode: PermissionMode::Yolo,
    });

    for _ in 0..2 {
        let taken = runtime.try_take_next_prompt(&tracer).expect("a prompt is waiting");
        assert_eq!(taken.route.model, next);
        assert!(taken.agent_settings.fast_mode);
        assert_eq!(taken.permission.mode, PermissionMode::Yolo);
        runtime.finish_processing(&tracer);
    }
}

#[test]
fn a_prompt_queued_after_a_settings_change_is_queued_with_it() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime.sync_queued_prompt_fast_mode(true);
    runtime
        .enqueue_prompt(prompt("later"), &tracer)
        .expect("an open runtime accepts a prompt");
    let taken = runtime.try_take_next_prompt(&tracer).expect("a prompt is waiting");
    assert!(taken.agent_settings.fast_mode);
}

#[test]
fn what_the_turn_in_flight_was_told_outlives_a_later_change() {
    let mut runtime = WorkerRuntime::new();
    let fallback = permission();
    assert_eq!(runtime.effective_permission_snapshot(fallback), fallback);

    let active = PermissionSnapshot {
        mode: PermissionMode::Ask,
    };
    runtime.set_active_permission_snapshot(active);
    assert_eq!(runtime.effective_permission_snapshot(fallback), active);

    runtime.clear_active_permission_snapshot();
    assert_eq!(runtime.effective_permission_snapshot(fallback), fallback);
}

#[test]
fn an_override_decides_how_the_turn_in_flight_is_run() {
    let mut runtime = WorkerRuntime::new();
    assert!(!runtime.effective_agent_turn_settings().fast_mode);

    let mut settings = runtime.effective_agent_turn_settings();
    settings.fast_mode = true;
    runtime.set_active_agent_turn_settings(settings);
    assert!(runtime.effective_agent_turn_settings().fast_mode);

    runtime.clear_active_agent_turn_settings();
    assert!(!runtime.effective_agent_turn_settings().fast_mode);
}

#[test]
fn a_finished_turn_is_no_longer_the_active_one() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("done soon"), &tracer)
        .expect("an open runtime accepts a prompt");
    runtime.try_take_next_prompt(&tracer).expect("a prompt is waiting");
    runtime.finish_processing(&tracer);
    assert!(!runtime.is_processing());
    assert!(runtime.active_turn_id().is_none());
}

#[test]
fn a_turn_that_did_not_come_off_the_queue_still_marks_the_worker_busy() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    assert!(!runtime.is_processing());

    runtime.begin_processing(&tracer);

    assert!(runtime.is_processing());
    assert!(
        runtime.active_turn_id().is_none(),
        "no prompt was queued, so there is no queued prompt to name"
    );

    runtime.finish_processing(&tracer);
    assert!(!runtime.is_processing());
}

#[test]
fn discarded_events_are_not_drawn() {
    let mut runtime = WorkerRuntime::new();
    runtime.push_event(WorkerEvent::ApiStatusText("gone".to_owned()));
    assert_eq!(runtime.pending_event_count(), 1);
    runtime.discard_events();
    assert_eq!(runtime.pending_event_count(), 0);
    assert!(runtime.take_events().is_empty());
}

fn checkpoint() -> trogonai_harness_session::RecoveryCheckpoint {
    trogonai_harness_session::RecoveryCheckpoint {
        disposition: RecoveryCheckpointDisposition::Continuable,
        turn_id: NonZeroU64::new(41).expect("a turn is never zero"),
        user: UserTurn::new("unfinished prompt"),
        assistant_source: DurableBytes::default(),
        execution: ExecutionMemory::default(),
        cause: ModelRecoveryCause::NetworkInterrupted,
        action: ModelRecoveryAction::Paused,
        tool_state: RecoveryToolState::default(),
        authority: TurnAuthority::new(
            ProviderId::Gateway,
            ModelId::new("anthropic/claude-opus-5").expect("a well-formed model id"),
        ),
        requested_fast_mode: false,
        fast_mode: false,
        attempts: ProviderAttempts::new(NonZeroUsize::new(3).expect("a provider is allowed at least one attempt")),
    }
}

fn running() -> (WorkerRuntime, Tracer) {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("go"), &tracer)
        .expect("an empty queue takes a prompt");
    runtime
        .try_take_next_prompt(&tracer)
        .expect("the prompt that was just queued");
    (runtime, tracer)
}

fn question(text: &str) -> QuestionBatchEntry {
    QuestionBatchEntry::new(text, Vec::new())
}

struct Refusing;

#[async_trait(?Send)]
impl PermissionObserver for Refusing {
    async fn observe(&self, _request: &PermissionRequest) -> Result<(), PermissionAskRefusedError> {
        Err(PermissionAskRefusedError::CapacityExceeded)
    }
}

struct FailingCommit;

impl PermissionCommit for FailingCommit {
    fn commit(&self) -> Result<(), PermissionCommitFailedError> {
        Err(PermissionCommitFailedError::CommitFailed)
    }
}

#[test]
fn a_permission_question_is_answered_by_the_person_who_was_asked() {
    let (mut runtime, tracer) = running();
    let asked = futures_executor::block_on(runtime.ask_permission(
        PermissionRequest::new(0, "write to a file").expect("a label a prompt can carry"),
        &tracer,
    ))
    .expect("a fresh runtime has request numbers left");
    let id = runtime
        .snapshot_state()
        .pending_permission
        .expect("a question is open")
        .request_id();
    assert_eq!(
        runtime.submit_permission_response(id, PromptResponse::new(PromptAnswer::Always, None), &tracer,),
        PermissionSubmissionResult::Accepted
    );
    let answer = futures_executor::block_on(asked.answer());
    assert_eq!(answer.answer(), PromptAnswer::Always);
    assert!(
        runtime.snapshot_state().pending_permission.is_none(),
        "an answered question is no longer open"
    );
}

#[test]
fn an_answer_naming_another_question_is_refused_as_stale() {
    let (mut runtime, tracer) = running();
    let asked = futures_executor::block_on(runtime.ask_permission(
        PermissionRequest::new(0, "write to a file").expect("a label a prompt can carry"),
        &tracer,
    ))
    .expect("a fresh runtime has request numbers left");
    let id = runtime
        .snapshot_state()
        .pending_permission
        .expect("a question is open")
        .request_id();
    assert_eq!(
        runtime.submit_permission_response(id + 1, PromptResponse::new(PromptAnswer::Once, None), &tracer,),
        PermissionSubmissionResult::Stale
    );
    assert!(
        runtime.snapshot_state().pending_permission.is_some(),
        "the question that was actually asked is still open"
    );
    drop(runtime);
    assert_eq!(
        futures_executor::block_on(asked.answer()).answer(),
        PromptAnswer::Deny,
        "a runtime that goes away refuses what it was asked"
    );
}

#[test]
fn an_answer_to_nothing_is_refused() {
    let (mut runtime, tracer) = running();
    assert_eq!(
        runtime.submit_permission_response(
            1,
            PromptResponse::new(PromptAnswer::Once, Some("go ahead".to_owned())),
            &tracer,
        ),
        PermissionSubmissionResult::NoPending
    );
}

#[test]
fn a_runtime_asked_to_stop_takes_no_more_answers() {
    let (mut runtime, tracer) = running();
    futures_executor::block_on(runtime.ask_permission(
        PermissionRequest::new(0, "write to a file").expect("a label a prompt can carry"),
        &tracer,
    ))
    .expect("a fresh runtime has request numbers left");
    runtime.request_stop();
    assert_eq!(
        runtime.submit_permission_response(1, PromptResponse::new(PromptAnswer::Always, None), &tracer,),
        PermissionSubmissionResult::NoPending
    );
}

#[test]
fn an_observer_that_refuses_leaves_the_question_unasked() {
    let (mut runtime, tracer) = running();
    let refused = futures_executor::block_on(runtime.ask_permission_observed(
        PermissionRequest::new(0, "write to a file").expect("a label a prompt can carry"),
        Some(&Refusing),
        &tracer,
    ));
    assert_eq!(refused.err(), Some(PermissionAskRefusedError::CapacityExceeded));
    assert!(
        runtime.snapshot_state().pending_permission.is_none(),
        "a question nobody would record was never asked"
    );
}

#[test]
fn an_answer_that_cannot_be_written_down_leaves_the_question_open() {
    let (mut runtime, tracer) = running();
    let asked = futures_executor::block_on(runtime.ask_permission(
        PermissionRequest::new(0, "write to a file").expect("a label a prompt can carry"),
        &tracer,
    ))
    .expect("a fresh runtime has request numbers left");
    let id = runtime
        .snapshot_state()
        .pending_permission
        .expect("a question is open")
        .request_id();
    assert_eq!(
        runtime.submit_permission_response_after_commit(
            id,
            PromptResponse::new(PromptAnswer::Always, None),
            Some(&FailingCommit),
            &tracer,
        ),
        Err(PermissionCommitFailedError::CommitFailed)
    );
    assert!(
        runtime.snapshot_state().pending_permission.is_some(),
        "a decision that was not written down did not answer anything"
    );
    drop(runtime);
    assert_eq!(futures_executor::block_on(asked.answer()).answer(), PromptAnswer::Deny);
}

#[test]
fn cancelling_an_approval_turn_refuses_what_was_asked() {
    let (mut runtime, tracer) = running();
    runtime
        .enqueue_prompt(prompt("and then this"), &tracer)
        .expect("a queue behind a running turn takes a prompt");
    let asked = futures_executor::block_on(runtime.ask_permission(
        PermissionRequest::new(0, "write to a file").expect("a label a prompt can carry"),
        &tracer,
    ))
    .expect("a fresh runtime has request numbers left");
    runtime.cancel_approval_turn(&tracer);
    assert_eq!(futures_executor::block_on(asked.answer()).answer(), PromptAnswer::Deny);
    assert_eq!(
        runtime.queue_review_reason(),
        Some(QueueReviewReason::PostCancel),
        "a cancelled approval holds the queue for review"
    );
    assert!(runtime.signals().is_cancel_requested());
}

#[test]
fn a_batch_of_questions_comes_back_answered() {
    let (mut runtime, tracer) = running();
    let asked = runtime.ask_question_batch(vec![question("which one?")], &tracer);
    assert!(
        runtime
            .take_events()
            .iter()
            .any(|event| matches!(event, WorkerEvent::QuestionRequested)),
        "a surface is told there is something to ask"
    );
    assert_eq!(
        runtime
            .snapshot_pending_question_batch()
            .expect("a batch is open")
            .entries
            .len(),
        1
    );
    runtime.submit_question_batch_answer(Some(vec!["the first".to_owned()]), &tracer);
    assert_eq!(
        futures_executor::block_on(asked.answers()),
        Some(vec!["the first".to_owned()])
    );
    assert!(runtime.snapshot_pending_question_batch().is_none());
}

#[test]
fn a_declined_batch_answers_nothing() {
    let (mut runtime, tracer) = running();
    let asked = runtime.ask_question_batch(vec![question("which one?")], &tracer);
    assert!(runtime.cancel_pending_question_batch());
    assert!(!runtime.cancel_pending_question_batch());
    assert_eq!(futures_executor::block_on(asked.answers()), None);
}

#[test]
fn reaping_an_old_question_waiter_preserves_a_newer_active_question() {
    let (mut runtime, tracer) = running();
    let old = runtime.ask_mcp_elicitation(vec![question("old?")], &tracer);
    let current = runtime.ask_mcp_elicitation(vec![question("current?")], &tracer);
    drop(old);
    assert!(!runtime.reap_abandoned_question_batch());
    assert!(runtime.snapshot_pending_question_batch().is_some());
    runtime.submit_question_batch_answer(Some(vec!["yes".to_owned()]), &tracer);
    assert_eq!(
        futures_executor::block_on(current.answers()),
        Some(vec!["yes".to_owned()])
    );
}

#[test]
fn reaping_an_abandoned_question_removes_only_its_closed_waiter() {
    let (mut runtime, tracer) = running();
    let asked = runtime.ask_mcp_elicitation(vec![question("abandoned?")], &tracer);
    assert!(!runtime.reap_abandoned_question_batch());
    drop(asked);
    assert!(runtime.reap_abandoned_question_batch());
    assert!(!runtime.reap_abandoned_question_batch());
    assert!(runtime.snapshot_pending_question_batch().is_none());
}

#[test]
fn a_batch_says_who_is_asking() {
    let (mut runtime, tracer) = running();
    assert_eq!(
        runtime.pending_question_batch_source(),
        QuestionPromptSource::AgentQuestion,
        "nothing being asked reads as the model asking"
    );
    let _asked = runtime.ask_route_recovery(vec![question("retry?")], &tracer);
    assert_eq!(
        runtime.pending_question_batch_source(),
        QuestionPromptSource::RouteRecovery
    );
    let _elicited = runtime.ask_mcp_elicitation(vec![question("which server?")], &tracer);
    assert_eq!(
        runtime.pending_question_batch_source(),
        QuestionPromptSource::McpElicitation
    );
}

#[test]
fn a_grant_already_held_is_not_added_twice() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("go"), &tracer)
        .expect("an empty queue takes a prompt");
    let grant = SessionGrant::new("Write", "/repo/main.rs");
    runtime.propagate_grant(grant.clone());
    runtime.propagate_grant(grant.clone());
    assert_eq!(runtime.queued.len(), 1);
    assert_eq!(runtime.queued[0].grants.grants(), [grant]);
}

#[test]
fn every_queued_prompt_takes_the_sessions_permissions() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("go"), &tracer)
        .expect("an empty queue takes a prompt");
    let grant = SessionGrant::new("bash", "**");
    let next = PermissionSnapshot {
        mode: PermissionMode::Ask,
    };
    let mut held = SessionGrants::new();
    held.allow(grant.clone());
    runtime.sync_queued_prompt_permission_state(&held, next);
    assert_eq!(runtime.queued[0].grants.grants(), [grant]);
    assert_eq!(runtime.queued[0].permission, next);
}

fn finished(text: &str) -> HistoryTurn {
    HistoryTurn::Assistant(Box::new(AssistantHistoryTurn::new(UserTurn::new(text), "done")))
}

#[test]
fn a_queued_prompt_is_shown_the_turn_it_waited_behind() {
    let tracer = Tracer::disabled();
    let mut runtime = WorkerRuntime::new();
    runtime
        .enqueue_prompt(prompt("and then this"), &tracer)
        .expect("an empty queue takes a prompt");
    runtime
        .propagate_history_turn(&finished("do the thing"), 10)
        .expect("a turn that attaches nothing changes no catalog");
    assert_eq!(runtime.queued[0].history.len(), 1);
    assert!(
        runtime.queued[0].root_user_intent_context.is_some(),
        "the session's root request is written down once there is a turn behind it"
    );
}

#[test]
fn nothing_queued_means_nothing_to_bring_up_to_date() {
    let mut runtime = WorkerRuntime::new();
    runtime
        .propagate_history_turn(&finished("do the thing"), 10)
        .expect("an empty queue cannot fail to be brought up to date");
}

#[test]
fn a_prompt_queued_during_a_turn_holds_that_turns_snapshots() {
    let tracer = Tracer::disabled();
    let recorder = Arc::new(Recorder::default());
    let mut runtime = WorkerRuntime::new();
    runtime.begin_active_prompt_snapshots(ActivePromptSnapshotOwnership::new(
        vec![image(1, "/snap/one.png")],
        recorder.clone(),
    ));
    runtime
        .enqueue_prompt(prompt("and then this"), &tracer)
        .expect("an empty queue takes a prompt");
    runtime
        .propagate_history_turn(&finished("do the thing"), 10)
        .expect("a turn that attaches nothing changes no catalog");
    assert_eq!(runtime.queued[0].snapshot_file_holds.len(), 1);
    runtime.end_active_prompt_snapshots();
    assert!(
        recorder.taken().is_empty(),
        "the queued prompt is still holding the files"
    );
    runtime.clear_queued_prompts(&[], recorder.as_ref(), &tracer);
    assert_eq!(recorder.taken().as_slice(), ["/snap/one.png"]);
}
