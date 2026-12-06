//! The queue between a person typing and the model answering.
//!
//! What could not go with the mutex is the handful of flags a turn already in
//! flight has to be able to see change: a cancel arrives from a keystroke while
//! the loop that owns the runtime is inside a model call and is not going to
//! come back for `&mut self` until it returns. Those three flags are
//! [`TurnSignals`], which is a handle anything may hold a copy of, and they are
//! the only shared state left.

use std::slice;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use futures_channel::oneshot;

use trogonai_harness_contracts::permission::SessionGrant;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_images::{ImageCatalog, ImageCatalogError, SnapshotDiscarder, discard_unreferenced_snapshots};
use trogonai_harness_output::compaction_activity::{Feedback, Outcome};
use trogonai_harness_permissions::grant::SessionGrants;
use trogonai_harness_permissions::{
    PermissionRequest, PromptAnswer, PromptResponse, RootContextError, RootUserContext,
};
use trogonai_harness_session::compaction::snapshot_owned_context_history;
use trogonai_harness_types::chat::ImageAttachment;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::lifecycle::{ToolLifecycleEvent, TurnFinished};
use trogonai_harness_types::question::QuestionBatchEntry;
use trogonai_harness_types::recovery::{ModelRecoveryAction, RouteRecoveryKind};
use trogonai_harness_types::{ModelId, StepId, ToolCallId, TurnId};

use crate::compaction_trace::{CompactionJournal, trace_compaction_log};
use crate::prompt_queue::{
    AgentTurnSettings, BeginPromptWithSkillBindings, ContextCompactionTask, PermissionSnapshot, PromptDelivery,
    QueuePreview, QueueReviewReason, QueuedPrompt, QueuedPromptDraft, skill_bindings_from_display_spans,
};
use crate::snapshot_ownership::ActivePromptSnapshotOwnership;
use crate::worker_event::{WorkerEvent, WorkerEventBatch};
use crate::worker_state::{
    FinalizationFailure, InteractiveAdmissionSnapshot, PendingPermissionReview, PendingQuestionBatchSnapshot,
    PermissionSubmissionResult, QuestionPromptSource, QuestionResponse, StateSnapshot,
};

pub(crate) use crate::constants::WORKER_TRACE_SCOPE;

/// What a turn already in flight can be told from outside the loop running it.
///
/// They stay atomic here for the same reason they are atomic there: everything else about the
/// runtime is reached through `&mut self`, and a turn holding that reference for the length of
/// a model call is exactly when somebody needs to be able to interrupt it.
#[derive(Debug, Clone, Default)]
pub struct TurnSignals(Arc<Signals>);

#[derive(Debug, Default)]
struct Signals {
    cancel: AtomicBool,
    recovery_pause: AtomicBool,
    connectivity_wait: AtomicBool,
}

impl TurnSignals {
    /// Signals for a turn nobody has asked anything of.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Asks the turn in flight to stop.
    pub fn request_cancel(&self) {
        self.0.cancel.store(true, Ordering::SeqCst);
    }

    /// Asks the turn in flight to stop while keeping its recovery checkpoint.
    ///
    /// The ordinary cancel flag is what wakes the socket already being watched,
    /// so a pause sets both: the typed pause flag is what tells agent policy at
    /// the boundary that this was not an interruption.
    pub fn request_recovery_pause(&self) {
        self.0.recovery_pause.store(true, Ordering::SeqCst);
        self.request_cancel();
    }

    /// Whether a stop has been asked for.
    #[must_use]
    pub fn is_cancel_requested(&self) -> bool {
        self.0.cancel.load(Ordering::SeqCst)
    }

    /// Whether the stop that was asked for was a recovery pause.
    #[must_use]
    pub fn is_recovery_pause_requested(&self) -> bool {
        self.0.recovery_pause.load(Ordering::SeqCst)
    }

    /// Whether the turn is waiting on the network rather than on the model.
    #[must_use]
    pub fn is_connectivity_wait_active(&self) -> bool {
        self.0.connectivity_wait.load(Ordering::SeqCst)
    }

    fn set_connectivity_wait(&self, active: bool) {
        self.0.connectivity_wait.store(active, Ordering::SeqCst);
    }

    pub(crate) fn clear_for_new_turn(&self) {
        self.0.cancel.store(false, Ordering::SeqCst);
        self.0.recovery_pause.store(false, Ordering::SeqCst);
        self.0.connectivity_wait.store(false, Ordering::SeqCst);
    }
}

/// Why a prompt was not accepted onto the queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum EnqueueRefusedError {
    /// A turn could not be finished off, so nothing more may be started.
    #[error("a turn could not be finalized, so the queue is closed")]
    FinalizationFailed,
    /// The runtime has been asked to stop.
    #[error("the worker has been asked to stop")]
    Stopped,
    /// A recovery continuation needs a queue nothing else is using.
    #[error("a recovery continuation cannot queue behind other work")]
    RecoveryBusy,
}

/// Former name of [`EnqueueRefusedError`].
pub type EnqueueRefused = EnqueueRefusedError;

/// Where the number on the next permission question comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PermissionRequestIds(u64);

impl Default for PermissionRequestIds {
    fn default() -> Self {
        Self(1)
    }
}

impl PermissionRequestIds {
    fn take(&mut self) -> Result<u64, PermissionAskRefusedError> {
        if self.0 == 0 {
            return Err(PermissionAskRefusedError::RequestIdExhausted);
        }
        let id = self.0;
        self.0 = id.checked_add(1).unwrap_or(0);
        Ok(id)
    }
}

/// Why a queued prompt could not be brought up to date with a finished turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum HistoryPropagationFailedError {
    /// The turn attaches an image a queued prompt already knows differently.
    #[error(transparent)]
    Images(#[from] ImageCatalogError),
    /// The refreshed root request is longer than one is allowed to be.
    #[error(transparent)]
    RootContext(#[from] RootContextError),
}

/// Former name of [`HistoryPropagationFailedError`].
pub type HistoryPropagationFailed = HistoryPropagationFailedError;

/// Why a permission question could not be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PermissionAskRefusedError {
    /// Every request number has been handed out.
    #[error("no request number is left to ask under")]
    RequestIdExhausted,
    /// Whoever keeps the record of open questions would not take it.
    #[error("the question could not be registered")]
    RegistrationFailed,
    /// Whoever keeps the record of open questions has no room left.
    #[error("no room is left to register the question")]
    CapacityExceeded,
}

/// Former name of [`PermissionAskRefusedError`].
pub type PermissionAskRefused = PermissionAskRefusedError;

/// Something told about a permission question at the moment it is asked.
///
/// Asking is asynchronous because recording the question is a durable write: the
/// observer this exists for is the approval registry, which files the question
/// in the child's records before anyone is shown it. `?Send` because the only
/// implementor a turn hands over holds the runtime through an [`Rc`], which the
/// executor never moves across threads.
///
/// [`Rc`]: std::rc::Rc
#[async_trait(?Send)]
pub trait PermissionObserver {
    /// Records that this question is now open.
    ///
    /// # Errors
    ///
    /// Returns [`PermissionAskRefusedError::RegistrationFailed`] or
    /// [`PermissionAskRefusedError::CapacityExceeded`] when the question cannot be
    /// recorded, which stops it being asked at all.
    async fn observe(&self, request: &PermissionRequest) -> Result<(), PermissionAskRefusedError>;
}

/// The durable write an answer has to survive before it counts.
pub trait PermissionCommit {
    /// Writes the answer down.
    ///
    /// # Errors
    ///
    /// Returns [`PermissionCommitFailedError`] when the write did not happen, which
    /// leaves the question open rather than answered.
    fn commit(&self) -> Result<(), PermissionCommitFailedError>;
}

/// An answer that could not be written down.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PermissionCommitFailedError {
    /// The write did not happen.
    #[error("the permission decision could not be committed")]
    CommitFailed,
    /// There was no room to write it.
    #[error("no room is left to commit the permission decision")]
    CapacityExceeded,
}

/// Former name of [`PermissionCommitFailedError`].
pub type PermissionCommitFailed = PermissionCommitFailedError;

#[derive(Debug)]
pub(crate) struct PendingPermission {
    request: PermissionRequest,
    responder: oneshot::Sender<PromptResponse>,
}

#[derive(Debug)]
pub(crate) struct PendingQuestion {
    batch: PendingQuestionBatchSnapshot,
    responder: oneshot::Sender<QuestionResponse>,
}

/// A permission question that has been asked and not yet answered.
///
/// There is no worker thread here, so the wait is the value the asking turn awaits.
#[derive(Debug)]
pub struct PermissionAsked {
    answer: oneshot::Receiver<PromptResponse>,
}

impl PermissionAsked {
    /// What the person decided.
    pub async fn answer(self) -> PromptResponse {
        self.answer
            .await
            .unwrap_or_else(|_| PromptResponse::new(PromptAnswer::Deny, None))
    }
}

/// A batch of questions that has been asked and not yet answered.
#[derive(Debug)]
pub struct QuestionAsked {
    answer: oneshot::Receiver<QuestionResponse>,
}

impl QuestionAsked {
    /// One answer per question, in the order they were asked, or nothing when
    /// the person declined or the runtime stopped.
    pub async fn answers(self) -> Option<Vec<String>> {
        match self.answer.await {
            Ok(QuestionResponse::Answered(labels)) => Some(labels),
            Ok(QuestionResponse::Cancelled | QuestionResponse::Pending) | Err(_) => None,
        }
    }
}

/// The queue of prompts, the events on their way back out, and what a turn is
/// allowed to assume while it runs.
#[derive(Default)]
pub struct WorkerRuntime {
    pub(crate) signals: TurnSignals,
    pub(crate) queued: Vec<QueuedPrompt>,
    pub(crate) queued_history: Vec<HistoryTurn>,
    pub(crate) queued_context_compaction: Option<ContextCompactionTask>,
    pub(crate) active_context_compaction: bool,
    pub(crate) events: Vec<WorkerEvent>,
    pub(crate) processing: bool,
    pub(crate) active_turn_id: Option<TurnId>,
    pub(crate) stop_requested: bool,
    pub(crate) finalization_failure: Option<FinalizationFailure>,
    pub(crate) recovery_continuation_ready: bool,
    pub(crate) queue_admission: Option<QueueReviewReason>,
    pub(crate) turn_start_held: bool,
    pub(crate) agent_turn_settings: AgentTurnSettings,
    pub(crate) active_agent_turn_settings: Option<AgentTurnSettings>,
    pub(crate) active_permission_snapshot: Option<PermissionSnapshot>,
    pub(crate) permission_request_ids: PermissionRequestIds,
    pub(crate) pending_permission: Option<PendingPermission>,
    pub(crate) pending_question: Option<PendingQuestion>,
    pub(crate) active_prompt_snapshots: Option<ActivePromptSnapshotOwnership>,
    pub(crate) steering_cancel_turn_id: Option<TurnId>,
    pub(crate) direct_steering_closed: bool,
    pub(crate) compaction_presentation: trogonai_harness_output::compaction_activity::State,
    compaction_journal: Option<Arc<dyn CompactionJournal>>,
    pub(crate) active_tool_calls: std::collections::HashSet<ToolCallId>,
    pub(crate) tool_phase_step_id: Option<StepId>,
    pub(crate) history_publication: crate::worker_history_publication::HistoryPublicationState,
}

impl WorkerRuntime {
    /// An empty runtime with nothing asked of it.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the always-on compaction journal `/trace` reads.
    pub fn set_compaction_journal(&mut self, journal: Arc<dyn CompactionJournal>) {
        self.compaction_journal = Some(journal);
    }

    /// The flags a turn in flight watches.
    ///
    /// Anything that needs to interrupt a turn holds a copy of this rather than
    /// a reference to the runtime, because the runtime is busy being the turn.
    #[must_use]
    pub fn signals(&self) -> TurnSignals {
        self.signals.clone()
    }

    /// Replaces the interrupt flags with handles another owner already shares.
    ///
    /// Interactive turns install the composition worker's signals here so a
    /// Ctrl-C on the UI thread reaches the ask composer mid-call.
    pub fn install_signals(&mut self, signals: TurnSignals) {
        self.signals = signals;
    }

    /// Refuses any further prompt.
    pub fn request_stop(&mut self) {
        self.stop_requested = true;
        if let Some(task) = self.queued_context_compaction.take()
            && let Some(id) = task.operation_id
        {
            self.compaction_presentation.settle(
                id,
                Feedback {
                    outcome: Outcome::Cancelled,
                    ..Feedback::default()
                },
                trogonai_harness_types::UnixMillis::new(0),
            );
        }
        if self.processing
            && let Some(ref op) = self.compaction_presentation.snapshot.operation
            && op.turn_id.map(TurnId::new) == self.active_turn_id
            && op.active()
        {
            self.compaction_presentation.stopping(op.id);
        }
    }

    /// Stops the turn in flight and refuses any further prompt.
    pub fn request_shutdown(&mut self) {
        self.signals.request_cancel();
        self.request_stop();
    }

    /// Asks the turn in flight to stop, and pauses the queue for review.
    ///
    /// Answers whether there was anything queued to review.
    pub fn request_cancel_with_queue_review(&mut self, tracer: &Tracer) -> bool {
        let paused = self.begin_queue_review(QueueReviewReason::PostCancel, tracer);
        let processing = self.processing;
        let queued = self.queued.len();
        trace_log!(
            tracer,
            WORKER_TRACE_SCOPE,
            "cancel requested processing={processing} queued={queued} queue_paused={paused}"
        );
        self.signals.request_cancel();
        paused
    }

    /// Adds an event for whoever is drawing the turn.
    pub fn push_event(&mut self, event: WorkerEvent) {
        self.track_tool_lifecycle_for_boundaries(&event);
        self.apply_recovery_state_event(&event);
        self.events.push(event);
    }

    /// Puts events at the front of the queue, ahead of anything already there.
    pub fn prepend_events(&mut self, events: Vec<WorkerEvent>) {
        if events.is_empty() {
            return;
        }
        self.events.splice(0..0, events);
    }

    /// Reports that a turn ended.
    ///
    /// Pushing cannot fail here, so the latch is only ever set by
    /// [`Self::latch_finalization_failure`].
    pub fn push_turn_finished(&mut self, event: TurnFinished) {
        self.push_event(WorkerEvent::ToolLifecycle(Box::new(ToolLifecycleEvent::TurnFinished(
            event,
        ))));
    }

    fn apply_recovery_state_event(&mut self, event: &WorkerEvent) {
        match event {
            WorkerEvent::RouteRecoveryStatus(status) => {
                let waiting = matches!(
                    &status.kind,
                    RouteRecoveryKind::AutoRetry(progress)
                        if progress.action == ModelRecoveryAction::WaitingForConnectivity
                );
                self.signals.set_connectivity_wait(waiting);
                self.recovery_continuation_ready = matches!(status.kind, RouteRecoveryKind::TerminalProviderError(_));
            }
            WorkerEvent::ClearRouteRecoveryStatus
            | WorkerEvent::FinishPrompt(_)
            | WorkerEvent::ErrorText(_)
            | WorkerEvent::RestoreFailedPrompt(_) => {
                self.signals.set_connectivity_wait(false);
                self.recovery_continuation_ready = false;
            }
            WorkerEvent::ToolLifecycle(lifecycle) => {
                if matches!(**lifecycle, ToolLifecycleEvent::TurnFinished(_)) {
                    self.signals.set_connectivity_wait(false);
                }
            }
            _ => {}
        }
    }

    /// Records that a turn could not be finished off, and closes admission.
    ///
    /// Only the first is kept. A second failure says nothing the first did not,
    /// and replacing it would lose the turn that actually broke.
    pub fn latch_finalization_failure(&mut self, failure: FinalizationFailure, tracer: &Tracer) {
        if let Some(first) = self.finalization_failure {
            let turn_id = failure.turn_id.get();
            let first_turn_id = first.turn_id.get();
            trace_log!(
                tracer,
                WORKER_TRACE_SCOPE,
                "duplicate finalization failure ignored turn_id={turn_id} first_turn_id={first_turn_id}"
            );
        } else {
            self.finalization_failure = Some(failure);
        }
        self.stop_requested = true;
        self.signals.request_cancel();
    }

    /// Whether a person may still ask for anything.
    #[must_use]
    pub fn interactive_admission_snapshot(&self) -> InteractiveAdmissionSnapshot {
        if let Some(failure) = self.finalization_failure {
            return InteractiveAdmissionSnapshot::FinalizationFailed(failure);
        }
        if self.stop_requested {
            return InteractiveAdmissionSnapshot::Stopped;
        }
        InteractiveAdmissionSnapshot::Open
    }

    /// Takes everything waiting to be drawn, and whether a stop was asked for.
    pub fn take_event_batch(&mut self) -> WorkerEventBatch {
        let batch = WorkerEventBatch::new(std::mem::take(&mut self.events));
        if self.signals.is_cancel_requested() {
            batch.cancelled()
        } else {
            batch
        }
    }

    /// Takes everything waiting to be drawn.
    pub fn take_events(&mut self) -> Vec<WorkerEvent> {
        self.take_event_batch().events
    }

    /// Throws away everything waiting to be drawn.
    pub fn discard_events(&mut self) {
        self.events.clear();
    }

    /// Accepts a prompt onto the queue and answers with the turn it becomes.
    ///
    /// # Errors
    ///
    /// [`EnqueueRefusedError`] naming why nothing was queued. A prompt that carries
    /// a recovery checkpoint is refused unless the queue is empty and the
    /// runtime is either idle or terminally paused, because a continuation
    /// resumes the turn that is in flight and cannot be made to wait behind
    /// another one.
    pub fn enqueue_prompt(&mut self, prompt: QueuedPrompt, tracer: &Tracer) -> Result<TurnId, EnqueueRefusedError> {
        self.admit_prompt_internal(prompt, false, tracer)
    }

    pub(crate) fn admit_prompt_internal(
        &mut self,
        mut prompt: QueuedPrompt,
        steer_if_active: bool,
        tracer: &Tracer,
    ) -> Result<TurnId, EnqueueRefusedError> {
        if self.finalization_failure.is_some() {
            return Err(EnqueueRefusedError::FinalizationFailed);
        }
        if self.stop_requested {
            return Err(EnqueueRefusedError::Stopped);
        }
        if prompt.recovery.is_some()
            && !recovery_continuation_admission(
                self.processing,
                self.queued_work_count(),
                self.recovery_continuation_ready,
            )
        {
            return Err(EnqueueRefusedError::RecoveryBusy);
        }

        let mut interrupt_after_admission = false;
        let explicitly_cancelled =
            self.signals.is_cancel_requested() && self.steering_cancel_turn_id != self.active_turn_id;
        if let Some(active_turn_id) = self.active_turn_id
            && steer_if_active
            && self.processing
            && !explicitly_cancelled
        {
            prompt.delivery = PromptDelivery::ActiveTurn(active_turn_id);
            interrupt_after_admission = !self.has_steering_wait_boundary();
        }

        if prompt.turn_id.get() == 0 {
            prompt.turn_id = TurnId::new(tracer.next_turn().get());
        }
        prompt.agent_settings = self.agent_turn_settings.clone();

        let turn_id = prompt.turn_id;
        self.queued.push(prompt);
        if interrupt_after_admission {
            if Self::same_turn_steering_eligible(self.queued.last().expect("just pushed")) {
                self.steering_cancel_turn_id = self.active_turn_id;
            }
            self.signals.request_cancel();
        }
        let queue_depth = self.queued.len();
        let queued = self
            .queued
            .last()
            .expect("the prompt that was just pushed is still there");
        let prompt_bytes = queued.prompt.len();
        let fast_mode = queued.agent_settings.fast_mode;
        let effort = queued.agent_settings.effort.label();
        trace_log!(
            tracer,
            WORKER_TRACE_SCOPE,
            "queued prompt bytes={prompt_bytes} queue_depth={queue_depth} fast_mode={fast_mode} effort={effort}"
        );
        Ok(turn_id)
    }

    /// Pauses the queue so a person can look at what is waiting.
    ///
    /// Answers whether there was anything to look at. A review already under
    /// way for another reason is upgraded to [`QueueReviewReason::PostCancel`]
    /// but never downgraded: a cancel is the stronger claim on the queue.
    pub fn begin_queue_review(&mut self, reason: QueueReviewReason, tracer: &Tracer) -> bool {
        if self.queued.is_empty() {
            return false;
        }
        match self.queue_admission {
            Some(current) => {
                if reason == QueueReviewReason::PostCancel && current != QueueReviewReason::PostCancel {
                    self.queue_admission = Some(QueueReviewReason::PostCancel);
                }
            }
            None => {
                self.queue_admission = Some(reason);
                let label = reason.label();
                let queued = self.queued.len();
                trace_log!(
                    tracer,
                    WORKER_TRACE_SCOPE,
                    "queue review started reason={label} queued={queued}"
                );
            }
        }
        true
    }

    /// Why the queue is paused, when it is.
    #[must_use]
    pub const fn queue_review_reason(&self) -> Option<QueueReviewReason> {
        self.queue_admission
    }

    /// Lets the queue move again, and answers whether it had been paused.
    pub fn resume_queue_review(&mut self, tracer: &Tracer) -> bool {
        let Some(reason) = self.queue_admission.take() else {
            return false;
        };
        let label = reason.label();
        let queued = self.queued.len();
        trace_log!(
            tracer,
            WORKER_TRACE_SCOPE,
            "queue review resumed reason={label} queued={queued}"
        );
        true
    }

    /// Holds turn admission, but only while nothing is running or waiting.
    pub fn try_hold_turn_start(&mut self, tracer: &Tracer) -> bool {
        if self.processing || self.queued_work_count() > 0 || self.turn_start_held {
            return false;
        }
        self.turn_start_held = true;
        trace_log!(tracer, WORKER_TRACE_SCOPE, "turn start hold acquired");
        true
    }

    /// Lets turns start again.
    pub fn release_turn_start_hold(&mut self, tracer: &Tracer) {
        if !self.turn_start_held {
            return;
        }
        self.turn_start_held = false;
        trace_log!(tracer, WORKER_TRACE_SCOPE, "turn start hold released");
    }

    /// What is waiting, as a person may see and edit it.
    #[must_use]
    pub fn queued_prompt_drafts(&self) -> Vec<QueuedPromptDraft> {
        self.queued.iter().map(QueuedPrompt::draft).collect()
    }

    /// Puts edited drafts back onto the queue.
    ///
    /// Answers false, changing nothing, when the queue is not paused for
    /// review, when two drafts claim the same turn, or when a draft names a
    /// turn that is no longer queued. Every draft is checked before any is
    /// applied, so a batch that cannot be fully applied is not partly applied.
    ///
    /// # Errors
    ///
    /// [`ImageCatalogError`] when the edited images cannot be reconciled with
    /// what the conversation had already authorized. Nothing is changed.
    pub fn replace_queued_prompt_drafts(
        &mut self,
        drafts: &[QueuedPromptDraft],
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> Result<bool, ImageCatalogError> {
        if drafts.is_empty() {
            return Ok(true);
        }
        if self.queue_admission.is_none() {
            return Ok(false);
        }
        for (index, draft) in drafts.iter().enumerate() {
            if drafts[..index].iter().any(|prior| prior.turn_id == draft.turn_id) {
                return Ok(false);
            }
            if !self.queued.iter().any(|queued| queued.turn_id == draft.turn_id) {
                return Ok(false);
            }
        }

        let mut catalogs: Vec<ImageCatalog> = Vec::with_capacity(drafts.len());
        for draft in drafts {
            let queued = self
                .queued
                .iter()
                .find(|queued| queued.turn_id == draft.turn_id)
                .expect("every draft was just checked against the queue");
            catalogs.push(
                queued
                    .authorized_image_catalog
                    .replacing_current_images(&queued.images, &draft.images)?,
            );
        }

        for (draft, catalog) in drafts.iter().zip(catalogs) {
            let Some(queued) = self.queued.iter_mut().find(|queued| queued.turn_id == draft.turn_id) else {
                continue;
            };
            let released = std::mem::replace(&mut queued.images, draft.images.clone());
            queued.prompt.clone_from(&draft.prompt);
            queued.authorized_image_catalog = catalog;
            queued.skill_bindings = skill_bindings_from_display_spans(&draft.skill_display_spans);
            queued.skill_display_spans.clone_from(&draft.skill_display_spans);
            queued.review_draft.clone_from(&draft.review_draft);
            discard_unreferenced_snapshots(discarder, &released, queued.authorized_image_catalog.attachments());
            let turn_id = queued.turn_id.get();
            let bytes = queued.prompt.len();
            trace_log!(
                tracer,
                WORKER_TRACE_SCOPE,
                "queued prompt draft replaced turn_id={turn_id} bytes={bytes}"
            );
        }
        Ok(true)
    }

    /// Takes a waiting prompt off the queue and throws it away.
    ///
    /// Answers whether there was one. `retained_images` is what something else
    /// still points at, and whose snapshots therefore survive.
    pub fn delete_queued_prompt_draft(
        &mut self,
        turn_id: TurnId,
        retained_images: &[ImageAttachment],
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) -> bool {
        let Some(index) = self.queued.iter().position(|queued| queued.turn_id == turn_id) else {
            return false;
        };
        let removed = self.queued.remove(index);
        removed.mark_steering_not_applied();
        discard_unreferenced_snapshots(discarder, &removed.images, retained_images);
        let id = turn_id.get();
        let remaining = self.queued.len();
        trace_log!(
            tracer,
            WORKER_TRACE_SCOPE,
            "queued prompt draft deleted turn_id={id} remaining={remaining}"
        );
        true
    }

    /// Starts the next waiting prompt, when one may start.
    ///
    /// Answers `None` while the queue is empty, paused for review, held, or
    /// stopped. Taking a prompt clears everything the last turn was told and
    /// records the begin-prompt event a surface draws the turn from, so a
    /// caller cannot start a turn that nothing on screen accounts for.
    pub fn try_take_next_prompt(&mut self, tracer: &Tracer) -> Option<QueuedPrompt> {
        if self.queued.is_empty() || self.queue_admission.is_some() || self.turn_start_held || self.stop_requested {
            return None;
        }

        let mut job = self.queued.remove(0);
        job.mark_steering_not_applied();
        if job.recovery.is_none() {
            let turn = job.user_turn();
            if job.skill_bindings.is_empty() && job.skill_display_spans.is_empty() {
                self.events.push(WorkerEvent::BeginPrompt(Box::new(turn)));
            } else {
                self.events.push(WorkerEvent::BeginPromptWithSkillBindings(Box::new(
                    BeginPromptWithSkillBindings {
                        prompt: turn,
                        skill_bindings: job.skill_bindings.clone(),
                        skill_display_spans: job.skill_display_spans.clone(),
                    },
                )));
            }
        }
        job.review_draft = None;

        self.signals.clear_for_new_turn();
        self.recovery_continuation_ready = false;
        self.processing = true;
        self.active_turn_id = Some(job.turn_id);

        let bytes = job.prompt.len();
        let remaining = self.queued.len();
        let fast_mode = job.agent_settings.fast_mode;
        {
            let effort = job.agent_settings.effort.label();
            trace_log!(
                tracer,
                WORKER_TRACE_SCOPE,
                "begin prompt bytes={bytes} remaining_queue={remaining} fast_mode={fast_mode} effort={effort}"
            );
        }
        Some(job)
    }

    /// Reports that a turn is in flight that did not come off the prompt queue.
    ///
    /// [`WorkerRuntime::active_turn_id`] names the queued prompt a turn was started from, and a
    /// turn started this way was started from none; inventing one would make that accessor
    /// answer with a prompt nobody queued.
    pub fn begin_processing(&mut self, tracer: &Tracer) {
        let queued = self.queued.len();
        trace_log!(tracer, WORKER_TRACE_SCOPE, "begin processing off queue queued={queued}");
        self.processing = true;
    }

    /// Reports that the turn in flight is over.
    pub fn finish_processing(&mut self, tracer: &Tracer) {
        if let Some(turn_id) = self.active_turn_id {
            if let Some(ref op) = self.compaction_presentation.snapshot.operation
                && op.turn_id.map(TurnId::new) == Some(turn_id)
                && op.active()
            {
                trace_compaction_log(
                    true,
                    self.compaction_journal.as_deref(),
                    tracer,
                    None,
                    &format!("unsettled operation at worker finish turn_id={}", turn_id.get()),
                );
                let feedback = trogonai_harness_output::compaction_activity::failure(
                    trogonai_harness_output::compaction_activity::CompactionError::Aborted,
                    op.stage(),
                    self.signals.is_cancel_requested(),
                );
                self.compaction_presentation
                    .settle(op.id, feedback, trogonai_harness_types::UnixMillis::new(0));
            }
            for prompt in &mut self.queued {
                if prompt.delivery.active_turn_id() == Some(turn_id) {
                    prompt.delivery = crate::prompt_queue::PromptDelivery::Continuation;
                }
            }
        }
        self.active_context_compaction = false;
        self.steering_cancel_turn_id = None;
        self.active_tool_calls.clear();
        self.tool_phase_step_id = None;
        let queued = self.queued.len();
        trace_log!(tracer, WORKER_TRACE_SCOPE, "finish processing queued={queued}");
        self.processing = false;
        self.active_turn_id = None;
        self.signals.set_connectivity_wait(false);
    }

    pub(crate) fn queued_work_count(&self) -> usize {
        self.queued.len() + usize::from(self.queued_context_compaction.is_some())
    }

    pub(crate) fn has_active_tool_boundary(&self) -> bool {
        self.tool_phase_step_id.is_some() || !self.active_tool_calls.is_empty()
    }

    pub(crate) fn compaction_in_flight(&self) -> bool {
        self.active_context_compaction
            || self
                .compaction_presentation
                .snapshot
                .operation
                .as_ref()
                .is_some_and(|operation| operation.active())
    }

    pub(crate) fn has_steering_wait_boundary(&self) -> bool {
        self.has_active_tool_boundary() || self.compaction_in_flight()
    }

    pub(crate) fn same_turn_steering_eligible(prompt: &QueuedPrompt) -> bool {
        prompt.images.is_empty() && prompt.skill_bindings.is_empty() && prompt.skill_display_spans.is_empty()
    }

    pub(crate) fn track_tool_lifecycle_for_boundaries(&mut self, event: &WorkerEvent) {
        crate::worker_work::track_tool_boundary_event(self, event);
    }

    /// Whether a turn is in flight.
    #[must_use]
    pub const fn is_processing(&self) -> bool {
        self.processing
    }

    /// Whether turn admission is held for pending prompt presentation.
    #[must_use]
    pub const fn is_turn_start_held(&self) -> bool {
        self.turn_start_held
    }

    /// The turn in flight, when there is one.
    #[must_use]
    pub const fn active_turn_id(&self) -> Option<TurnId> {
        self.active_turn_id
    }

    /// How many prompts are waiting, and whether they are held for review.
    #[must_use]
    pub fn queue_preview(&self) -> QueuePreview {
        if self.queued.is_empty() {
            return QueuePreview::default();
        }
        QueuePreview {
            count: self.queued.len(),
            paused: self.queue_admission.is_some(),
        }
    }

    /// How many prompts are waiting.
    #[must_use]
    pub fn queued_prompt_count(&self) -> usize {
        self.queued_work_count()
    }

    /// How many events are waiting to be drawn.
    #[must_use]
    pub const fn pending_event_count(&self) -> usize {
        self.events.len()
    }

    /// Throws away everything waiting, and ends any review.
    pub fn clear_queued_prompts(
        &mut self,
        retained_images: &[ImageAttachment],
        discarder: &dyn SnapshotDiscarder,
        tracer: &Tracer,
    ) {
        let dropped = self.queued.len();
        if dropped > 0 {
            trace_log!(tracer, WORKER_TRACE_SCOPE, "clear queued prompts dropped={dropped}");
        }
        for prompt in std::mem::take(&mut self.queued) {
            prompt.mark_steering_not_applied();
            discard_unreferenced_snapshots(discarder, &prompt.images, retained_images);
        }
        self.queue_admission = None;
    }

    /// Points every waiting prompt at a different model.
    pub fn sync_queued_prompt_model(&mut self, model: &ModelId) {
        for prompt in &mut self.queued {
            prompt.route.model = model.clone();
        }
    }

    /// Tells every waiting prompt what it may do without asking.
    pub fn sync_queued_prompt_permission_snapshot(&mut self, snapshot: PermissionSnapshot) {
        for prompt in &mut self.queued {
            prompt.permission = snapshot;
        }
    }

    /// Turns the fast route on or off, for what is waiting and what comes next.
    pub fn sync_queued_prompt_fast_mode(&mut self, enabled: bool) {
        self.agent_turn_settings.fast_mode = enabled;
        for prompt in &mut self.queued {
            prompt.agent_settings.fast_mode = enabled;
        }
    }

    /// Applies the effective premium choice to waiting and future turns.
    pub fn sync_queued_prompt_service_tier(
        &mut self,
        preference: trogonai_harness_types::service_tier::ServiceTierPreference,
    ) {
        self.agent_turn_settings.service_tier = preference;
        for prompt in &mut self.queued {
            prompt.agent_settings.service_tier = preference;
        }
    }

    /// Sets how hard the model is asked to think, for waiting and future turns.
    pub fn sync_queued_prompt_effort(&mut self, effort: &ReasoningEffort) {
        self.agent_turn_settings.effort = effort.clone();
        for prompt in &mut self.queued {
            prompt.agent_settings.effort = effort.clone();
        }
    }

    /// Overrides how the turn in flight is run.
    pub fn set_active_agent_turn_settings(&mut self, settings: AgentTurnSettings) {
        self.active_agent_turn_settings = Some(settings);
    }

    /// Drops the override, so future turns use the runtime's own settings.
    pub fn clear_active_agent_turn_settings(&mut self) {
        self.active_agent_turn_settings = None;
    }

    /// How the turn in flight is run.
    #[must_use]
    pub fn effective_agent_turn_settings(&self) -> AgentTurnSettings {
        self.active_agent_turn_settings
            .clone()
            .unwrap_or_else(|| self.agent_turn_settings.clone())
    }

    /// Overrides what the turn in flight may do without asking.
    pub const fn set_active_permission_snapshot(&mut self, snapshot: PermissionSnapshot) {
        self.active_permission_snapshot = Some(snapshot);
    }

    /// Drops the override.
    pub const fn clear_active_permission_snapshot(&mut self) {
        self.active_permission_snapshot = None;
    }

    /// What the turn in flight may do without asking, or `fallback` when
    /// nothing has overridden it.
    #[must_use]
    pub fn effective_permission_snapshot(&self, fallback: PermissionSnapshot) -> PermissionSnapshot {
        self.active_permission_snapshot.unwrap_or(fallback)
    }

    /// What the loop is doing, at this moment.
    ///
    /// That is a borrow of text computed inside the turn, which cannot outlive the turn, so the
    /// review slot is filled by whoever holds the change.
    #[must_use]
    pub fn snapshot_state(&self) -> StateSnapshot<'_> {
        StateSnapshot {
            processing: self.processing,
            active_turn_id: self.active_turn_id,
            queued_count: self.queued_work_count(),
            pending_event_count: self.events.len(),
            queue_review_reason: self.queue_admission,
            cancel_requested: self.signals.is_cancel_requested(),
            cancel_continues_turn: self.signals.is_cancel_requested()
                && self.steering_cancel_turn_id == self.active_turn_id,
            pending_permission: self
                .awaited_permission()
                .map(|pending| PendingPermissionReview::new(pending.request.clone())),
        }
    }

    /// Refuses the question a turn is blocked on and holds the queue for review.
    ///
    /// Cancelling while a person is being asked something has to answer the
    /// question too, or the turn stays blocked on a surface that has already
    /// stopped drawing it.
    pub fn cancel_approval_turn(&mut self, tracer: &Tracer) {
        self.begin_queue_review(QueueReviewReason::PostCancel, tracer);
        self.signals.request_cancel();
        self.resolve_pending_permission(PromptResponse::new(PromptAnswer::Deny, None), tracer);
    }

    /// Asks the person to allow a call, and answers when they have.
    ///
    /// # Errors
    ///
    /// Returns [`PermissionAskRefusedError::RequestIdExhausted`] when no request
    /// number is left.
    pub async fn ask_permission(
        &mut self,
        request: PermissionRequest,
        tracer: &Tracer,
    ) -> Result<PermissionAsked, PermissionAskRefusedError> {
        self.ask_permission_observed(request, None, tracer).await
    }

    /// The same, with somebody told about the question as it is asked.
    ///
    /// The observer runs before anything is recorded, so an observer that refuses leaves the
    /// runtime exactly as it was and the question unasked.
    ///
    /// # Errors
    ///
    /// Returns whatever the observer refused with, or
    /// [`PermissionAskRefusedError::RequestIdExhausted`] when no request number is
    /// left.
    pub async fn ask_permission_observed(
        &mut self,
        request: PermissionRequest,
        observer: Option<&dyn PermissionObserver>,
        tracer: &Tracer,
    ) -> Result<PermissionAsked, PermissionAskRefusedError> {
        let request = request.numbered(self.permission_request_ids.take()?);
        if let Some(observer) = observer {
            observer.observe(&request).await?;
        }
        if self.pending_permission.is_some() {
            trace_log!(
                tracer,
                WORKER_TRACE_SCOPE,
                "permission question replaced reason=request_replaced"
            );
        }
        let (responder, answer) = oneshot::channel();
        self.pending_permission = Some(PendingPermission { request, responder });
        Ok(PermissionAsked { answer })
    }

    /// Answers the permission question numbered `expected_request_id`.
    pub fn submit_permission_response(
        &mut self,
        expected_request_id: u64,
        response: PromptResponse,
        tracer: &Tracer,
    ) -> PermissionSubmissionResult {
        if let Some(blocked) = self.permission_submission_blocked(expected_request_id) {
            Self::discard_permission_response(&response, blocked.label(), tracer);
            return blocked;
        }
        self.resolve_pending_permission(response, tracer);
        PermissionSubmissionResult::Accepted
    }

    /// The same, once the answer has been written down.
    ///
    /// The answer becomes visible to the waiting turn only after the write
    /// succeeds, so that the question keeps its identity across the write and a
    /// failed write leaves it open rather than answered.
    ///
    /// # Errors
    ///
    /// Returns [`PermissionCommitFailedError`] when the write did not happen, and
    /// the answer is dropped.
    pub fn submit_permission_response_after_commit(
        &mut self,
        expected_request_id: u64,
        response: PromptResponse,
        commit: Option<&dyn PermissionCommit>,
        tracer: &Tracer,
    ) -> Result<PermissionSubmissionResult, PermissionCommitFailedError> {
        if let Some(blocked) = self.permission_submission_blocked(expected_request_id) {
            Self::discard_permission_response(&response, blocked.label(), tracer);
            return Ok(blocked);
        }
        if let Some(commit) = commit
            && let Err(failure) = commit.commit()
        {
            Self::discard_permission_response(&response, "commit_failed", tracer);
            return Err(failure);
        }
        self.resolve_pending_permission(response, tracer);
        Ok(PermissionSubmissionResult::Accepted)
    }

    fn permission_submission_blocked(&self, expected_request_id: u64) -> Option<PermissionSubmissionResult> {
        let Some(pending) = self.awaited_permission() else {
            return Some(PermissionSubmissionResult::NoPending);
        };
        if pending.request.id() == expected_request_id {
            None
        } else {
            Some(PermissionSubmissionResult::Stale)
        }
    }

    /// The question a turn is blocked on, when one is being asked.
    ///
    /// A decided question is taken by the turn that asked it the moment it is decided, so there
    /// is one answer here.
    fn awaited_permission(&self) -> Option<&PendingPermission> {
        if !self.processing || self.stop_requested {
            return None;
        }
        self.pending_permission.as_ref()
    }

    fn resolve_pending_permission(&mut self, response: PromptResponse, tracer: &Tracer) -> bool {
        if self.awaited_permission().is_none() {
            Self::discard_permission_response(&response, "unawaited", tracer);
            return false;
        }
        let Some(pending) = self.pending_permission.take() else {
            return false;
        };
        if pending.responder.send(response).is_err() {
            trace_log!(
                tracer,
                WORKER_TRACE_SCOPE,
                "permission decision dropped reason=nobody_waiting"
            );
        }
        true
    }

    fn discard_permission_response(response: &PromptResponse, reason: &str, tracer: &Tracer) {
        if let Some(feedback) = response.feedback() {
            trace_log!(
                tracer,
                WORKER_TRACE_SCOPE,
                "approval feedback discarded reason={reason} bytes={}",
                feedback.len()
            );
        }
    }

    /// Asks the person a batch of questions the model wants answered.
    pub fn ask_question_batch(&mut self, entries: Vec<QuestionBatchEntry>, tracer: &Tracer) -> QuestionAsked {
        self.ask_question_batch_from(entries, QuestionPromptSource::AgentQuestion, tracer)
    }

    /// The same, for a route that stopped working.
    pub fn ask_route_recovery(&mut self, entries: Vec<QuestionBatchEntry>, tracer: &Tracer) -> QuestionAsked {
        self.ask_question_batch_from(entries, QuestionPromptSource::RouteRecovery, tracer)
    }

    /// The same, for an MCP server that asked something.
    pub fn ask_mcp_elicitation(&mut self, entries: Vec<QuestionBatchEntry>, tracer: &Tracer) -> QuestionAsked {
        self.ask_question_batch_from(entries, QuestionPromptSource::McpElicitation, tracer)
    }

    fn ask_question_batch_from(
        &mut self,
        entries: Vec<QuestionBatchEntry>,
        source: QuestionPromptSource,
        tracer: &Tracer,
    ) -> QuestionAsked {
        if self.pending_question.is_some() {
            trace_log!(
                tracer,
                WORKER_TRACE_SCOPE,
                "question batch replaced reason=request_replaced"
            );
        }
        let (responder, answer) = oneshot::channel();
        self.pending_question = Some(PendingQuestion {
            batch: PendingQuestionBatchSnapshot::new(entries).asked_by(source),
            responder,
        });
        self.events.push(WorkerEvent::QuestionRequested);
        QuestionAsked { answer }
    }

    /// Answers the questions being asked, or declines to.
    pub fn submit_question_batch_answer(&mut self, answers: Option<Vec<String>>, tracer: &Tracer) {
        let Some(pending) = self.pending_question.take() else {
            trace_log!(
                tracer,
                WORKER_TRACE_SCOPE,
                "ignored late question response pending=false"
            );
            return;
        };
        let response = answers.map_or(QuestionResponse::Cancelled, QuestionResponse::Answered);
        let _ = pending.responder.send(response);
    }

    /// Declines the questions being asked, if any are.
    pub fn cancel_pending_question_batch(&mut self) -> bool {
        let Some(pending) = self.pending_question.take() else {
            return false;
        };
        let _ = pending.responder.send(QuestionResponse::Cancelled);
        true
    }

    /// Reaps a question only after its answer waiter has been dropped.
    pub fn reap_abandoned_question_batch(&mut self) -> bool {
        if self
            .pending_question
            .as_ref()
            .is_some_and(|pending| pending.responder.is_canceled())
        {
            self.cancel_pending_question_batch()
        } else {
            false
        }
    }

    /// What is being asked, when anything is.
    #[must_use]
    pub fn snapshot_pending_question_batch(&self) -> Option<PendingQuestionBatchSnapshot> {
        self.pending_question.as_ref().map(|pending| pending.batch.clone())
    }

    /// Who is asking.
    #[must_use]
    pub fn pending_question_batch_source(&self) -> QuestionPromptSource {
        self.pending_question
            .as_ref()
            .map_or(QuestionPromptSource::AgentQuestion, |pending| pending.batch.source)
    }

    /// Gives every queued prompt the permissions the session now holds.
    pub fn sync_queued_prompt_permission_state(&mut self, grants: &SessionGrants, snapshot: PermissionSnapshot) {
        for prompt in &mut self.queued {
            prompt.grants = grants.clone();
            prompt.permission = snapshot;
        }
    }

    /// Gives every queued prompt one more permission the session now holds.
    ///
    /// A prompt that already holds it is left alone, so that a grant repeated
    /// across turns does not grow the list a queued prompt carries.
    pub fn propagate_grant(&mut self, grant: SessionGrant) {
        for prompt in &mut self.queued {
            prompt.grants.allow(grant.clone());
        }
    }

    /// Brings every queued prompt up to date with a turn that just finished.
    ///
    /// A prompt queued during a turn was built against the conversation as it
    /// stood then. By the time it runs, the turn it was queued behind has
    /// finished, and the model has to be shown that turn as well: its history,
    /// the images it is now allowed to look at, and what the session's root
    /// request looks like with one more turn behind it.
    ///
    /// Every prompt's replacement is computed before any is stored, so a queue
    /// is either brought fully up to date or left exactly as it was.
    ///
    /// # Errors
    ///
    /// Returns [`HistoryPropagationFailedError`] when the finished turn attaches an
    /// image a queued prompt already knows under a different name, or when the
    /// refreshed root request is longer than one is allowed to be.
    pub fn propagate_history_turn(
        &mut self,
        turn: &HistoryTurn,
        max_history_turns: usize,
    ) -> Result<(), HistoryPropagationFailedError> {
        if self.queued.is_empty() {
            return Ok(());
        }
        let handed_over = self
            .active_prompt_snapshots
            .as_mut()
            .and_then(ActivePromptSnapshotOwnership::handoff);

        let mut prepared = Vec::with_capacity(self.queued.len());
        for prompt in &self.queued {
            let catalog = prompt.authorized_image_catalog.merging_history_turn(turn)?;
            let root_user_intent_context = match &prompt.root_user_intent_context {
                Some(context) => context.refreshed(&prompt.prompt, turn)?,
                None => RootUserContext::from_history(&prompt.prompt, slice::from_ref(turn))?,
            };
            let mut history = prompt.history.clone();
            history.push(turn.clone());
            let history = snapshot_owned_context_history(&history, 0, max_history_turns);
            prepared.push((catalog, root_user_intent_context, history));
        }

        for (prompt, (catalog, root_user_intent_context, history)) in self.queued.iter_mut().zip(prepared) {
            prompt.authorized_image_catalog = catalog;
            prompt.root_user_intent_context = Some(root_user_intent_context);
            prompt.history = history;
            if let Some(hold) = handed_over.clone() {
                prompt.snapshot_file_holds.push(hold);
            }
        }
        Ok(())
    }

    /// Takes responsibility for the snapshot files of the turn about to run.
    pub fn begin_active_prompt_snapshots(&mut self, ownership: ActivePromptSnapshotOwnership) {
        self.active_prompt_snapshots = Some(ownership);
    }

    /// Lets go of the turn's snapshot files, deleting any nothing took over.
    pub fn end_active_prompt_snapshots(&mut self) {
        self.active_prompt_snapshots = None;
    }
}

impl Drop for WorkerRuntime {
    fn drop(&mut self) {
        for prompt in &self.queued {
            prompt.mark_steering_not_applied();
        }
    }
}

/// Whether a recovery continuation may be queued.
///
/// A continuation resumes the turn that is already in flight, so it may only
/// queue against an empty queue, and only when either nothing is running or
/// what is running has published its terminal pause and can do no more model
/// work. The second case is what lets a continuation queue while the paused
/// turn is still finalizing.
const fn recovery_continuation_admission(processing: bool, queued_count: usize, terminal_pause_ready: bool) -> bool {
    queued_count == 0 && (!processing || terminal_pause_ready)
}

#[cfg(test)]
mod tests;
