//! Reduction of worker events into an interactive application surface.

use std::collections::VecDeque;

use trogonai_harness_contracts::AttentionKind;
use trogonai_harness_contracts::permission::SessionGrant;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_interaction::app_worker_runtime::{
    AssistantTextDrainResult, CancellationEvent, CancelledEventAdmission, WorkerEventHandler,
    batch_segment_ends_interrupted, cancelled_tool_start_admission,
};
use trogonai_harness_output::tool_activity::{
    LifecycleSnapshot, LifecycleTransition, ToolLifecyclePhase, ToolPresentationRecord,
};
use trogonai_harness_permissions::{ApprovalPrompt, PermissionRequest};
use trogonai_harness_text::DiffEntryPayload;
use trogonai_harness_text::markdown_payload::{CodeBlockPayload, TablePayload};
use trogonai_harness_text::markdown_stream::Event as PresentationEvent;
use trogonai_harness_tooling::Stream;
use trogonai_harness_types::{
    StreamState, ToolActivityKind, ToolLifecycleEvent, ToolLifecycleId, TurnId, TurnPhase, TurnPhaseUpdate, UnixMillis,
};

use crate::prompt_queue::{SkillBinding, SkillDisplaySpan};
use crate::question_prompt::{FreeformSlot, QuestionPrompt};
use crate::route_recovery_record::route_recovery_full_detail_notice;
use crate::worker_event::{WorkerEvent, WorkerEventBatch};
use crate::worker_runtime::WorkerRuntime;
use crate::worker_state::{
    InteractiveAdmissionSnapshot, PendingQuestionBatchSnapshot, QuestionPromptSource, StateSnapshot,
};

/// Why a worker-surface tick could not be completed.
#[derive(Debug, thiserror::Error)]
pub enum WorkerSurfaceError<E> {
    /// A turn failed to publish its final boundary, so admission is closed.
    #[error("a turn could not publish its final presentation boundary")]
    TurnFinalizationDeliveryFailed,
    /// The application surface rejected an effect.
    #[error("the application surface rejected a worker effect")]
    Surface(E),
}

/// Modal state returned after the application synchronizes worker snapshots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModalState {
    /// Whether an approval is visible.
    pub approval_active: bool,
    /// Whether a question is visible.
    pub question_active: bool,
}

impl ModalState {
    const fn active(self) -> bool {
        self.approval_active || self.question_active
    }
}

/// A prompt that has just appeared and is waiting on a person.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttentionAlert {
    /// The turn that is blocked.
    pub turn: TurnId,
    /// What the person is being asked for.
    pub kind: AttentionKind,
}

/// The outcome of synchronizing a prompt with the worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PromptSync {
    /// Whether the prompt appeared, disappeared, or was replaced.
    pub visibility_changed: bool,
    /// Set only by the synchronization that made the prompt appear.
    pub alert: Option<AttentionAlert>,
}

impl PromptSync {
    const fn between(
        was_active: bool,
        is_active: bool,
        changed: bool,
        turn: Option<TurnId>,
        kind: AttentionKind,
    ) -> Self {
        let alert = if !was_active && is_active {
            let turn = match turn {
                Some(turn) => turn,
                None => TurnId::new(0),
            };
            Some(AttentionAlert { turn, kind })
        } else {
            None
        };
        Self {
            visibility_changed: changed,
            alert,
        }
    }
}

/// Mirrors the worker's pending permission onto the approval prompt.
///
/// Whichever caller finds the prompt closed and opens it owns the alert, so
/// the frame, input, and worker-tick paths cannot alert twice for one prompt.
pub fn sync_approval_prompt(
    prompt: &mut ApprovalPrompt,
    tracer: &Tracer,
    pending: Option<PermissionRequest>,
    turn: Option<TurnId>,
) -> PromptSync {
    let was_active = prompt.is_active();
    let changed = prompt.sync_request(tracer, pending);
    PromptSync::between(was_active, prompt.is_active(), changed, turn, AttentionKind::Permission)
}

/// Mirrors the worker's pending question batch onto the question prompt.
///
/// See [`sync_approval_prompt`] for who owns the alert.
pub fn sync_question_prompt(
    prompt: &mut QuestionPrompt,
    tracer: &Tracer,
    pending: Option<PendingQuestionBatchSnapshot>,
    turn: Option<TurnId>,
) -> PromptSync {
    let was_active = prompt.is_active();
    let kind = pending
        .as_ref()
        .map_or(AttentionKind::Question, |batch| question_attention(batch.source));
    match pending {
        Some(batch) => prompt.sync(tracer, &batch.entries, FreeformSlot::Offered),
        None if was_active => prompt.discard(tracer, "question_withdrawn"),
        None => {}
    }
    let is_active = prompt.is_active();
    PromptSync::between(was_active, is_active, was_active != is_active, turn, kind)
}

const fn question_attention(source: QuestionPromptSource) -> AttentionKind {
    match source {
        QuestionPromptSource::AgentQuestion | QuestionPromptSource::McpElicitation => AttentionKind::Question,
        QuestionPromptSource::RouteRecovery => AttentionKind::RouteRecovery,
    }
}

/// Application state and side effects used by the worker reducer.
///
/// Required methods are effects without which the event would not have been presented.
pub trait WorkerSurface {
    /// Error returned by a surface operation.
    type Error;

    /// Mutable presentation state for the turn being reduced.
    fn stream_state(&mut self) -> &mut StreamState;

    /// Current host time. Core implementations obtain this through `trogonai-harness-host`.
    fn now(&self) -> UnixMillis;

    /// Prevents a frame from observing a partially reduced event batch.
    fn begin_frame_admission_block(&mut self) {}

    /// Releases the frame-admission block.
    fn end_frame_admission_block(&mut self) {}

    /// Requests a footer repaint.
    fn request_footer(&mut self);

    /// Requests a modal repaint.
    fn request_modal(&mut self) {}

    /// Requests that visible animation restart from its first frame.
    fn request_animation_reset(&mut self) {}

    /// Completes the submitted-prompt transition.
    fn finish_submitted_prompt_transition(&mut self) {}

    /// Clears command-output presentation because a stream ended or restarted.
    fn reset_command_output(&mut self, _reason: &'static str) {}

    /// The command-output block that still needs a completion boundary.
    fn open_command_output_lifecycle_id(&self) -> Option<ToolLifecycleId> {
        None
    }

    /// Presents a worker notification.
    fn notification(&mut self, _event: trogonai_harness_background::notification::Notification) {}

    /// Synchronizes the current question snapshot.
    fn question_requested(
        &mut self,
        _question: Option<PendingQuestionBatchSnapshot>,
        _turn: Option<TurnId>,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Publishes route-recovery status.
    fn set_route_recovery_status(&mut self, _status: trogonai_harness_types::RouteRecoveryStatus, _now: UnixMillis) {}

    /// Clears route-recovery status, returning whether presentation changed.
    fn clear_route_recovery_status(&mut self) -> bool {
        false
    }

    /// Publishes a sticky provider status.
    fn set_api_status(&mut self, _text: String) {}

    /// Records accepted command output for session persistence.
    fn record_command_output(&mut self, _id: Option<&ToolLifecycleId>, _stream: Stream, _text: &str) {}

    /// Records an accepted command-output completion.
    fn record_command_output_complete(&mut self, _id: Option<&ToolLifecycleId>) {}

    /// Records a terminal lifecycle event for session persistence.
    fn record_tool_terminal(&mut self, _event: &ToolLifecycleEvent, _record: &ToolPresentationRecord) {}

    /// Appends one full-only detail record to the transcript shell.
    fn append_full_detail_record(
        &mut self,
        _notice: trogonai_harness_types::SemanticNotice,
    ) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Synchronizes approvals/questions and returns their visible state.
    fn sync_modals(
        &mut self,
        _worker: &StateSnapshot<'_>,
        _question: Option<PendingQuestionBatchSnapshot>,
    ) -> Result<ModalState, Self::Error> {
        Ok(ModalState::default())
    }

    /// Refreshes background task state before events are reduced.
    fn refresh_background_tasks(&mut self) {}

    /// Refreshes subagent projection after state synchronization.
    fn refresh_subagent_projection(&mut self) -> Result<(), Self::Error> {
        Ok(())
    }

    /// Expires transient status and advances visible animation.
    fn finish_tick(&mut self, _now: UnixMillis, _lifecycle: &LifecycleSnapshot) {}

    /// Latches the fatal admission failure on the containing application.
    fn mark_turn_finalization_delivery_failed(&mut self) {}
}

type RuntimeResult<T, E> = Result<T, WorkerSurfaceError<E>>;

/// The application-side worker runtime.
pub struct Runtime;

impl Runtime {
    /// Refuses work after stop and reports a fatal finalization failure.
    pub fn authorize_interactive_admission<S: WorkerSurface>(
        worker: &WorkerRuntime,
        surface: &mut S,
    ) -> RuntimeResult<bool, S::Error> {
        match worker.interactive_admission_snapshot() {
            InteractiveAdmissionSnapshot::Open => Ok(true),
            InteractiveAdmissionSnapshot::Stopped => Ok(false),
            InteractiveAdmissionSnapshot::FinalizationFailed(_) => {
                surface.mark_turn_finalization_delivery_failed();
                Err(WorkerSurfaceError::TurnFinalizationDeliveryFailed)
            }
        }
    }

    /// Refreshes background state, reduces one detached event batch, mirrors
    /// worker state, and advances presentation animation.
    pub fn tick<S, H>(worker: &mut WorkerRuntime, surface: &mut S, handlers: &mut H) -> RuntimeResult<(), S::Error>
    where
        S: WorkerSurface,
        H: ConcreteWorkerEventHandler<Error = S::Error>,
    {
        if !Self::authorize_interactive_admission(worker, surface)? {
            return Ok(());
        }
        surface.refresh_background_tasks();
        Self::drain_events(worker, surface, handlers)?;
        let lifecycle = handlers.lifecycle_snapshot();
        Self::sync_state(worker, surface, &lifecycle)?;
        surface
            .refresh_subagent_projection()
            .map_err(WorkerSurfaceError::Surface)?;
        let now = surface.now();
        surface.finish_tick(now, &lifecycle);
        Ok(())
    }

    /// Mirrors worker and modal activity into the visible stream.
    pub fn sync_state<S: WorkerSurface>(
        worker: &WorkerRuntime,
        surface: &mut S,
        lifecycle: &LifecycleSnapshot,
    ) -> RuntimeResult<(), S::Error> {
        let snapshot = worker.snapshot_state();
        let question = worker.snapshot_pending_question_batch();
        let modal = surface
            .sync_modals(&snapshot, question)
            .map_err(WorkerSurfaceError::Surface)?;
        let visible_worker_active = surface.stream_state().active
            && !snapshot.cancel_requested
            && (snapshot.processing
                || snapshot.pending_event_count > 0
                || (snapshot.queued_count > 0 && snapshot.queue_review_reason.is_none()));
        let awaiting_tool_terminal = snapshot.cancel_requested && lifecycle.active_tool_count > 0;
        if !modal.active() && !visible_worker_active && !awaiting_tool_terminal && surface.stream_state().active {
            *surface.stream_state() = StreamState::default();
            surface.request_footer();
        } else if modal.active() && !surface.stream_state().active {
            let now = surface.now();
            let stream = surface.stream_state();
            stream.active = true;
            stream.timing.started = Some(now);
            surface.request_footer();
        }
        let now = surface.now();
        sync_waiting_clock(surface.stream_state(), modal.active(), now);
        Ok(())
    }

    fn drain_events<S, H>(worker: &mut WorkerRuntime, surface: &mut S, handlers: &mut H) -> RuntimeResult<(), S::Error>
    where
        S: WorkerSurface,
        H: ConcreteWorkerEventHandler<Error = S::Error>,
    {
        let WorkerEventBatch {
            events,
            cancel_requested,
        } = worker.take_event_batch();
        let mut events: VecDeque<_> = events.into();
        surface.begin_frame_admission_block();
        let result = Self::reduce_detached_events(worker, surface, handlers, &mut events, cancel_requested);
        surface.end_frame_admission_block();

        if result.is_err() {
            let _ = handlers.finish_tool_lifecycle_batch();
            return result;
        }
        handlers
            .finish_tool_lifecycle_batch()
            .map_err(WorkerSurfaceError::Surface)
    }

    fn reduce_detached_events<S, H>(
        worker: &mut WorkerRuntime,
        surface: &mut S,
        handlers: &mut H,
        events: &mut VecDeque<WorkerEvent>,
        cancel_requested: bool,
    ) -> RuntimeResult<(), S::Error>
    where
        S: WorkerSurface,
        H: ConcreteWorkerEventHandler<Error = S::Error>,
    {
        let mut interrupted_segment = cancel_requested || concrete_batch_segment_ends_interrupted(events);
        let mut first = true;
        while let Some(event) = events.pop_front() {
            if !first
                && matches!(
                    event,
                    WorkerEvent::BeginPrompt(_) | WorkerEvent::BeginPromptWithSkillBindings(_)
                )
            {
                interrupted_segment = cancel_requested || concrete_segment_ends_interrupted_from(&event, events);
            }
            first = false;

            if interrupted_segment {
                match cancelled_event_admission(handlers, &event, events) {
                    CancelledEventAdmission::Admit => {}
                    CancelledEventAdmission::Drop => continue,
                    CancelledEventAdmission::DeferUntilClosure => {
                        retain_current_and_suffix(worker, event, events);
                        return Ok(());
                    }
                }
            }

            match event {
                WorkerEvent::BeginPrompt(prompt) => {
                    if !require_assistant_text_drain(handlers)? {
                        retain_current_and_suffix(worker, WorkerEvent::BeginPrompt(prompt), events);
                        return Ok(());
                    }
                    reset_stream(surface, true);
                    start_stream(surface);
                    surface.request_footer();
                    let result = handlers.write_user_prompt(*prompt);
                    surface.finish_submitted_prompt_transition();
                    result.map_err(WorkerSurfaceError::Surface)?;
                }
                WorkerEvent::BeginPromptWithSkillBindings(begin) => {
                    if !require_assistant_text_drain(handlers)? {
                        retain_current_and_suffix(worker, WorkerEvent::BeginPromptWithSkillBindings(begin), events);
                        return Ok(());
                    }
                    reset_stream(surface, true);
                    start_stream(surface);
                    surface.request_footer();
                    let result = handlers.write_user_prompt_with_skill_bindings(
                        begin.prompt,
                        &begin.skill_bindings,
                        &begin.skill_display_spans,
                    );
                    surface.finish_submitted_prompt_transition();
                    result.map_err(WorkerSurfaceError::Surface)?;
                }
                WorkerEvent::AppendUserFeedback(text) => {
                    handlers
                        .write_user_prompt(trogonai_harness_types::UserTurn::new(text))
                        .map_err(WorkerSurfaceError::Surface)?;
                    let stream = surface.stream_state();
                    if stream.active && stream.phase != TurnPhase::Thinking {
                        stream.phase = TurnPhase::Thinking;
                        surface.request_footer();
                    }
                }
                WorkerEvent::AssistantPresentation(presentation) => {
                    if presentation.requires_text_drain() && !require_assistant_text_drain(handlers)? {
                        retain_current_and_suffix(worker, WorkerEvent::AssistantPresentation(presentation), events);
                        return Ok(());
                    }
                    match *presentation {
                        PresentationEvent::Text(text) => {
                            handlers.append_text(&text).map_err(WorkerSurfaceError::Surface)?
                        }
                        PresentationEvent::Table(table) => {
                            handlers.append_table(table).map_err(WorkerSurfaceError::Surface)?
                        }
                        PresentationEvent::CodeBlock(block) => {
                            handlers.append_code_block(block).map_err(WorkerSurfaceError::Surface)?
                        }
                        PresentationEvent::ThematicRule => {
                            handlers.append_thematic_rule().map_err(WorkerSurfaceError::Surface)?
                        }
                    }
                }
                WorkerEvent::Notification(notification) => surface.notification(notification),
                WorkerEvent::QuestionRequested => {
                    if !require_assistant_text_drain(handlers)? {
                        retain_current_and_suffix(worker, WorkerEvent::QuestionRequested, events);
                        return Ok(());
                    }
                    surface
                        .question_requested(worker.snapshot_pending_question_batch(), worker.active_turn_id())
                        .map_err(WorkerSurfaceError::Surface)?;
                }
                WorkerEvent::OpenModelPicker => {
                    if !require_assistant_text_drain(handlers)? {
                        retain_current_and_suffix(worker, WorkerEvent::OpenModelPicker, events);
                        return Ok(());
                    }
                    handlers.open_model_picker().map_err(WorkerSurfaceError::Surface)?;
                    surface.request_modal();
                }
                WorkerEvent::SemanticNotice(notice) => {
                    if !require_assistant_text_drain(handlers)? {
                        retain_current_and_suffix(worker, WorkerEvent::SemanticNotice(notice), events);
                        return Ok(());
                    }
                    handlers.semantic_notice(*notice).map_err(WorkerSurfaceError::Surface)?;
                }
                WorkerEvent::FullDetailRecord(notice) => {
                    surface
                        .append_full_detail_record(*notice)
                        .map_err(WorkerSurfaceError::Surface)?;
                }
                WorkerEvent::RouteRecoveryStatus(status) => {
                    if !require_assistant_text_drain(handlers)? {
                        retain_current_and_suffix(worker, WorkerEvent::RouteRecoveryStatus(status), events);
                        return Ok(());
                    }
                    let now = surface.now();
                    let notice = route_recovery_full_detail_notice(status.as_ref());
                    surface.set_route_recovery_status(*status, now);
                    surface.request_footer();
                    surface
                        .append_full_detail_record(notice)
                        .map_err(WorkerSurfaceError::Surface)?;
                }
                WorkerEvent::ClearRouteRecoveryStatus => {
                    if surface.clear_route_recovery_status() {
                        surface.request_footer();
                    }
                }
                WorkerEvent::ApiStatusText(text) => {
                    reset_stream(surface, false);
                    surface.set_api_status(text);
                    surface.request_footer();
                }
                WorkerEvent::CommandOutput(chunk) => {
                    handlers
                        .command_output(chunk.lifecycle_id.clone(), chunk.stream, &chunk.text)
                        .map_err(WorkerSurfaceError::Surface)?;
                    surface.record_command_output(chunk.lifecycle_id.as_ref(), chunk.stream, &chunk.text);
                }
                WorkerEvent::CommandOutputComplete(id) => {
                    handlers
                        .command_output_complete(id.clone())
                        .map_err(WorkerSurfaceError::Surface)?;
                    surface.record_command_output_complete(id.as_ref());
                }
                WorkerEvent::ToolLifecycle(lifecycle) => {
                    if matches!(
                        *lifecycle,
                        ToolLifecycleEvent::Provisional(_) | ToolLifecycleEvent::AuthoritativeStarted(_)
                    ) && !require_assistant_text_drain(handlers)?
                    {
                        retain_current_and_suffix(worker, WorkerEvent::ToolLifecycle(lifecycle), events);
                        return Ok(());
                    }
                    apply_tool_lifecycle(surface, handlers, *lifecycle)?;
                }
                WorkerEvent::TurnTokenUpdate(update) => {
                    apply_turn_token_progress(surface, update);
                }
                WorkerEvent::TurnPhaseUpdate(update) => {
                    apply_turn_phase(worker, surface, update);
                }
                WorkerEvent::DiffBlock(diff) => handlers.diff_block(*diff).map_err(WorkerSurfaceError::Surface)?,
                WorkerEvent::FinishPrompt(finished) => {
                    flush_pending_command_output(surface, handlers)?;
                    reset_stream(surface, false);
                    surface.request_footer();
                    handlers
                        .append_history_turn(*finished)
                        .map_err(WorkerSurfaceError::Surface)?;
                }
                WorkerEvent::SessionGrant(grant) => {
                    handlers.session_grant(*grant).map_err(WorkerSurfaceError::Surface)?
                }
                WorkerEvent::ErrorText(notice) => {
                    if !require_assistant_text_drain(handlers)? {
                        retain_current_and_suffix(worker, WorkerEvent::ErrorText(notice), events);
                        return Ok(());
                    }
                    reset_stream(surface, false);
                    surface.request_footer();
                    let result = handlers.error_text(*notice);
                    surface.finish_submitted_prompt_transition();
                    result.map_err(WorkerSurfaceError::Surface)?;
                }
                WorkerEvent::ContextCompaction(_) | WorkerEvent::PrepareFreshPrompt(_) => {}
                WorkerEvent::RestoreFailedPrompt(_) => {}
            }
        }
        Ok(())
    }
}

/// Concrete payload binding for worker-event handlers.
pub trait ConcreteWorkerEventHandler:
    WorkerEventHandler<
        SkillBinding = SkillBinding,
        SkillDisplaySpan = SkillDisplaySpan,
        Table = TablePayload,
        CodeBlock = CodeBlockPayload,
        CommandStream = Stream,
        Diff = DiffEntryPayload,
        SessionGrant = SessionGrant,
        LifecycleSnapshot = LifecycleSnapshot,
        LifecycleRecord = ToolPresentationRecord,
        LifecycleTransition = LifecycleTransition,
    >
{
}

impl<T> ConcreteWorkerEventHandler for T where
    T: WorkerEventHandler<
            SkillBinding = SkillBinding,
            SkillDisplaySpan = SkillDisplaySpan,
            Table = TablePayload,
            CodeBlock = CodeBlockPayload,
            CommandStream = Stream,
            Diff = DiffEntryPayload,
            SessionGrant = SessionGrant,
            LifecycleSnapshot = LifecycleSnapshot,
            LifecycleRecord = ToolPresentationRecord,
            LifecycleTransition = LifecycleTransition,
        >
{
}

fn require_assistant_text_drain<H: ConcreteWorkerEventHandler>(handlers: &mut H) -> RuntimeResult<bool, H::Error> {
    handlers
        .drain_assistant_text()
        .map(|result| result == AssistantTextDrainResult::Drained)
        .map_err(WorkerSurfaceError::Surface)
}

fn retain_current_and_suffix(worker: &mut WorkerRuntime, current: WorkerEvent, suffix: &mut VecDeque<WorkerEvent>) {
    let mut retained = Vec::with_capacity(suffix.len() + 1);
    retained.push(current);
    retained.extend(suffix.drain(..));
    worker.prepend_events(retained);
}

fn cancellation_projection(event: &WorkerEvent) -> CancellationEvent<'_> {
    match event {
        WorkerEvent::BeginPrompt(_) | WorkerEvent::BeginPromptWithSkillBindings(_) => CancellationEvent::BeginPrompt,
        WorkerEvent::ToolLifecycle(lifecycle) => CancellationEvent::ToolLifecycle(lifecycle),
        _ => CancellationEvent::Other,
    }
}

fn concrete_batch_segment_ends_interrupted(events: &VecDeque<WorkerEvent>) -> bool {
    let projected: Vec<_> = events.iter().map(cancellation_projection).collect();
    batch_segment_ends_interrupted(&projected)
}

fn concrete_segment_ends_interrupted_from(current: &WorkerEvent, suffix: &VecDeque<WorkerEvent>) -> bool {
    let mut projected = Vec::with_capacity(suffix.len() + 1);
    projected.push(cancellation_projection(current));
    projected.extend(suffix.iter().map(cancellation_projection));
    batch_segment_ends_interrupted(&projected)
}

fn cancelled_event_admission<H: ConcreteWorkerEventHandler>(
    handlers: &H,
    event: &WorkerEvent,
    suffix: &VecDeque<WorkerEvent>,
) -> CancelledEventAdmission {
    match event {
        WorkerEvent::AssistantPresentation(_)
        | WorkerEvent::OpenModelPicker
        | WorkerEvent::SemanticNotice(_)
        | WorkerEvent::FullDetailRecord(_)
        | WorkerEvent::CommandOutput(_)
        | WorkerEvent::TurnTokenUpdate(_)
        | WorkerEvent::TurnPhaseUpdate(_)
        | WorkerEvent::DiffBlock(_) => CancelledEventAdmission::Drop,
        WorkerEvent::RouteRecoveryStatus(status) => {
            if route_recovery_is_paused(status) {
                CancelledEventAdmission::Admit
            } else {
                CancelledEventAdmission::Drop
            }
        }
        WorkerEvent::CommandOutputComplete(id) => {
            if id.as_ref().is_some_and(|id| {
                handlers.lifecycle_record(id).is_some_and(|record| {
                    record.phase == ToolLifecyclePhase::Terminal && record.activity_kind == ToolActivityKind::Command
                })
            }) {
                CancelledEventAdmission::Admit
            } else {
                CancelledEventAdmission::Drop
            }
        }
        WorkerEvent::ToolLifecycle(lifecycle) => match lifecycle.as_ref() {
            ToolLifecycleEvent::Provisional(started) => {
                let snapshot = handlers.lifecycle_snapshot();
                let watermark = snapshot.finalized_turn_watermark.unwrap_or_else(|| TurnId::new(0));
                let mut events = Vec::with_capacity(suffix.len() + 1);
                events.push(CancellationEvent::ToolLifecycle(lifecycle));
                events.extend(suffix.iter().map(cancellation_projection));
                cancelled_tool_start_admission(watermark, &started.id, &events)
            }
            ToolLifecycleEvent::AuthoritativeStarted(started) => {
                let snapshot = handlers.lifecycle_snapshot();
                let watermark = snapshot.finalized_turn_watermark.unwrap_or_else(|| TurnId::new(0));
                let mut events = Vec::with_capacity(suffix.len() + 1);
                events.push(CancellationEvent::ToolLifecycle(lifecycle));
                events.extend(suffix.iter().map(cancellation_projection));
                cancelled_tool_start_admission(watermark, &started.id, &events)
            }
            ToolLifecycleEvent::Progress { .. } => CancelledEventAdmission::Drop,
            ToolLifecycleEvent::Terminal(terminal) => {
                if handlers.lifecycle_record(&terminal.id).is_some() {
                    CancelledEventAdmission::Admit
                } else {
                    CancelledEventAdmission::Drop
                }
            }
            ToolLifecycleEvent::TurnFinished(_) => CancelledEventAdmission::Admit,
        },
        WorkerEvent::BeginPrompt(_)
        | WorkerEvent::BeginPromptWithSkillBindings(_)
        | WorkerEvent::ContextCompaction(_)
        | WorkerEvent::PrepareFreshPrompt(_)
        | WorkerEvent::AppendUserFeedback(_)
        | WorkerEvent::Notification(_)
        | WorkerEvent::QuestionRequested
        | WorkerEvent::ClearRouteRecoveryStatus
        | WorkerEvent::ApiStatusText(_)
        | WorkerEvent::FinishPrompt(_)
        | WorkerEvent::SessionGrant(_)
        | WorkerEvent::ErrorText(_)
        | WorkerEvent::RestoreFailedPrompt(_) => CancelledEventAdmission::Admit,
    }
}

fn route_recovery_is_paused(status: &trogonai_harness_types::RouteRecoveryStatus) -> bool {
    match &status.kind {
        trogonai_harness_types::RouteRecoveryKind::AutoRetry(progress) => {
            progress.action == trogonai_harness_types::ModelRecoveryAction::Paused
        }
        trogonai_harness_types::RouteRecoveryKind::TerminalProviderError(_) => true,
        trogonai_harness_types::RouteRecoveryKind::AutoRecovered { .. }
        | trogonai_harness_types::RouteRecoveryKind::ManualRetryWithoutFast { .. }
        | trogonai_harness_types::RouteRecoveryKind::ManualRecoveredWithoutFast
        | trogonai_harness_types::RouteRecoveryKind::Unsafe { .. }
        | trogonai_harness_types::RouteRecoveryKind::ContentFilter { .. } => false,
    }
}

fn apply_tool_lifecycle<S, H>(
    surface: &mut S,
    handlers: &mut H,
    lifecycle: ToolLifecycleEvent,
) -> RuntimeResult<(), S::Error>
where
    S: WorkerSurface,
    H: ConcreteWorkerEventHandler<Error = S::Error>,
{
    let tool_work_active = matches!(
        lifecycle,
        ToolLifecycleEvent::Provisional(_)
            | ToolLifecycleEvent::AuthoritativeStarted(_)
            | ToolLifecycleEvent::Progress { .. }
    );
    let transition = handlers
        .apply_tool_lifecycle(lifecycle.clone())
        .map_err(WorkerSurfaceError::Surface)?;
    if let Some(kind) = transition.applied_activity_kind {
        let stream = surface.stream_state();
        stream.chunks = stream.chunks.saturating_add(1);
        stream.activity.record(kind);
        stream.last_activity_kind = Some(kind);
    }
    if let ToolLifecycleEvent::Terminal(_) = &lifecycle
        && let Some(record) = &transition.terminal_record
    {
        surface.record_tool_terminal(&lifecycle, record);
    }
    let focused = transition.snapshot.focused_activity_kind;
    if tool_work_active {
        surface.stream_state().phase = TurnPhase::Running;
    }
    surface.stream_state().last_activity_kind = focused;
    if transition.focus_changed() {
        surface.request_animation_reset();
    }
    surface.request_footer();
    Ok(())
}

/// Adopts a phase the turn reported, and repaints only when it actually moved.
fn apply_turn_phase<S: WorkerSurface>(worker: &WorkerRuntime, surface: &mut S, update: TurnPhaseUpdate) {
    let active_turn = worker.active_turn_id();
    if surface.stream_state().apply_phase(active_turn, update) {
        surface.request_footer();
    }
}

fn apply_turn_token_progress<S: WorkerSurface>(surface: &mut S, update: trogonai_harness_types::TurnTokens) {
    let stream = surface.stream_state();
    if !stream.active {
        return;
    }
    let changed = stream.token_progress != update;
    stream.token_progress = update;
    if changed {
        surface.request_footer();
    }
}

fn flush_pending_command_output<S, H>(surface: &mut S, handlers: &mut H) -> RuntimeResult<(), S::Error>
where
    S: WorkerSurface,
    H: ConcreteWorkerEventHandler<Error = S::Error>,
{
    let Some(id) = surface.open_command_output_lifecycle_id() else {
        return Ok(());
    };
    handlers
        .command_output_complete(Some(id.clone()))
        .map_err(WorkerSurfaceError::Surface)?;
    surface.record_command_output_complete(Some(&id));
    Ok(())
}

fn start_stream<S: WorkerSurface>(surface: &mut S) {
    let now = surface.now();
    let stream = surface.stream_state();
    stream.active = true;
    stream.timing.started = Some(now);
}

fn reset_stream<S: WorkerSurface>(surface: &mut S, clear_route_recovery: bool) {
    *surface.stream_state() = StreamState::default();
    if clear_route_recovery && surface.clear_route_recovery_status() {
        surface.request_footer();
    }
    surface.reset_command_output("worker inactive");
}

fn sync_waiting_clock(stream: &mut StreamState, waiting: bool, now: UnixMillis) {
    match (waiting, stream.timing.waiting_since) {
        (true, None) => stream.timing.waiting_since = Some(now),
        (false, Some(started_waiting)) => {
            if let Some(started) = stream.timing.started {
                let waited = now.as_millis().saturating_sub(started_waiting.as_millis());
                stream.timing.started = Some(UnixMillis::new(started.as_millis().saturating_add(waited)));
            }
            stream.timing.waiting_since = None;
        }
        (true, Some(_)) | (false, None) => {}
    }
}

#[cfg(test)]
mod tests;
