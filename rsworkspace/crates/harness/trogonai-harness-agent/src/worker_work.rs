//! Compaction work, steering admission, and history publication on the worker queue.

use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_event;
use trogonai_harness_host::trace_log;
use trogonai_harness_output::compaction_activity::{self, Feedback, OperationId, Origin, Outcome, Stage};
use trogonai_harness_types::TurnId;
use trogonai_harness_types::lifecycle::ToolLifecycleEvent;

use crate::prompt_queue::{
    ContextCompactionTask, PromptDelivery, QueuedPrompt, SteeringBoundaryKind, SteeringBoundaryResult, WorkItem,
};
use crate::worker_event::WorkerEvent;
use crate::worker_runtime::{EnqueueRefusedError, WORKER_TRACE_SCOPE, WorkerRuntime};

/// Whether manual context compaction is waiting or underway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ContextCompactionStatus {
    /// No context compaction is waiting or running.
    #[default]
    Idle,
    /// A context compaction is waiting to start.
    Queued,
    /// A context compaction is in flight.
    Running,
}

/// What a surface reads about steering waiting behind the active turn.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SteeringPresentationSnapshot {
    /// Steering messages waiting behind the active turn.
    pub messages: Vec<String>,
    /// Feedback already accepted for the active turn.
    pub pending_feedback: Vec<String>,
    /// Whether queued steering waits for a safe boundary.
    pub waits_for_boundary: bool,
}

pub use crate::worker_event::{ContextCompaction, FreshPromptHistory, FreshPromptPreparation};
pub use crate::worker_history_publication::{HistoryPublicationError, HistoryPublicationWait};

/// Why context compaction could not be queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum ContextCompactionEnqueueError {
    #[error("a turn could not be finalized, so compaction cannot start")]
    /// A prior turn could not be finalized.
    FinalizationFailed,
    #[error("the worker has been asked to stop")]
    /// The worker is stopping.
    Stopped,
    #[error("the worker is already busy")]
    /// Other work is already queued or running.
    Busy,
}

pub use crate::worker_history_publication::ContextCompactionHandler;

pub(crate) fn track_tool_boundary_event(runtime: &mut WorkerRuntime, event: &WorkerEvent) {
    match event {
        WorkerEvent::ToolLifecycle(lifecycle) => match &**lifecycle {
            ToolLifecycleEvent::AuthoritativeStarted(started) => {
                if Some(started.id.turn) == runtime.active_turn_id {
                    runtime.active_tool_calls.insert(started.id.call.clone());
                }
            }
            ToolLifecycleEvent::Terminal(terminal) => {
                if Some(terminal.id.turn) == runtime.active_turn_id {
                    runtime.active_tool_calls.remove(&terminal.id.call);
                }
            }
            ToolLifecycleEvent::TurnFinished(finished) => {
                if Some(finished.turn) == runtime.active_turn_id {
                    runtime.active_tool_calls.clear();
                    runtime.tool_phase_step_id = None;
                }
            }
            ToolLifecycleEvent::Provisional(_) | ToolLifecycleEvent::Progress { .. } => {}
        },
        WorkerEvent::TurnPhaseUpdate(update) if Some(update.turn_id) == runtime.active_turn_id => match update.phase {
            trogonai_harness_types::TurnPhase::Running => {
                runtime.tool_phase_step_id = Some(update.step_id);
            }
            trogonai_harness_types::TurnPhase::WaitingForSubagent => {}
            trogonai_harness_types::TurnPhase::Thinking | trogonai_harness_types::TurnPhase::Generating => {
                if runtime.tool_phase_step_id != Some(update.step_id) {
                    runtime.tool_phase_step_id = None;
                }
            }
        },
        _ => {}
    }
}

impl WorkerRuntime {
    /// Opens a compaction activity and returns its presentation identity.
    pub fn begin_compaction_activity(
        &mut self,
        origin: Origin,
        turn_id: Option<TurnId>,
        now: trogonai_harness_types::UnixMillis,
    ) -> OperationId {
        self.compaction_presentation
            .begin(origin, turn_id.map(TurnId::get), now)
    }

    /// Records a compaction that was refused before it could run.
    pub fn reject_compaction_activity(&mut self, outcome: Outcome, now: trogonai_harness_types::UnixMillis) {
        if self
            .compaction_presentation
            .snapshot
            .operation
            .as_ref()
            .is_some_and(|op| op.active())
        {
            return;
        }
        let id = self.compaction_presentation.begin(Origin::Manual, None, now);
        self.compaction_presentation.settle(
            id,
            Feedback {
                outcome,
                ..Feedback::default()
            },
            now,
        );
    }

    /// Moves a compaction activity into its running stage.
    pub fn run_compaction_activity(&mut self, id: OperationId, stage: Stage) {
        self.compaction_presentation.running(id, stage);
    }

    /// Finishes a compaction activity with its feedback.
    pub fn settle_compaction_activity(
        &mut self,
        id: OperationId,
        feedback: Feedback,
        now: trogonai_harness_types::UnixMillis,
    ) {
        self.compaction_presentation.settle(id, feedback, now);
    }

    #[must_use]
    /// What the surface currently draws for context compaction.
    pub fn compaction_activity_snapshot(&self) -> compaction_activity::Snapshot {
        self.compaction_presentation.snapshot.clone()
    }

    /// Admits a prompt, steering the active turn when possible.
    pub fn admit_interactive_prompt(
        &mut self,
        prompt: QueuedPrompt,
        tracer: &Tracer,
    ) -> Result<TurnId, EnqueueRefusedError> {
        self.admit_prompt_internal(prompt, true, tracer)
    }

    /// Queues context compaction when no other work is active.
    pub fn enqueue_context_compaction(
        &mut self,
        mut task: ContextCompactionTask,
        tracer: &Tracer,
    ) -> Result<(), ContextCompactionEnqueueError> {
        if self.finalization_failure.is_some() {
            return Err(ContextCompactionEnqueueError::FinalizationFailed);
        }
        if self.stop_requested {
            return Err(ContextCompactionEnqueueError::Stopped);
        }
        if self.processing || !self.queued.is_empty() || self.queued_context_compaction.is_some() {
            return Err(ContextCompactionEnqueueError::Busy);
        }
        if task.turn_id.get() == 0 {
            task.turn_id = TurnId::new(tracer.next_turn().get());
        }
        if task.operation_id.is_none() {
            task.operation_id = Some(self.begin_compaction_activity(
                Origin::Manual,
                Some(task.turn_id),
                trogonai_harness_types::UnixMillis::new(0),
            ));
        }
        if let Some(id) = task.operation_id {
            self.compaction_presentation
                .queued(id, task.turn_id.get(), trogonai_harness_types::UnixMillis::new(0));
        }
        self.queued_context_compaction = Some(task);
        trace_log!(tracer, WORKER_TRACE_SCOPE, "context compaction enqueued");
        Ok(())
    }

    #[must_use]
    /// Whether context compaction is idle, queued, or running.
    pub fn context_compaction_status(&self) -> ContextCompactionStatus {
        if self.active_context_compaction {
            ContextCompactionStatus::Running
        } else if self.queued_context_compaction.is_some() {
            ContextCompactionStatus::Queued
        } else {
            ContextCompactionStatus::Idle
        }
    }

    /// Takes steering eligible at this turn boundary.
    pub fn take_steering_boundary(
        &mut self,
        turn_id: TurnId,
        kind: SteeringBoundaryKind,
        tracer: &Tracer,
    ) -> SteeringBoundaryResult {
        let result = self.take_steering_boundary_inner(turn_id, kind, tracer);
        let kind_label = match kind {
            SteeringBoundaryKind::Model => "model",
            SteeringBoundaryKind::Cancelled => "cancelled",
            SteeringBoundaryKind::Finalizing => "finalizing",
        };
        let outcome = match &result {
            SteeringBoundaryResult::None => "none",
            SteeringBoundaryResult::ContinueTurn(_) => "continue_turn",
            SteeringBoundaryResult::Handoff => "handoff",
            SteeringBoundaryResult::Interrupt => "interrupt",
        };
        let context = std::num::NonZeroU64::new(turn_id.get())
            .map_or_else(TraceContext::new, |turn| TraceContext::new().with_turn(turn));
        trace_event!(
            tracer,
            WORKER_TRACE_SCOPE,
            "steering_boundary_check",
            context,
            "kind={kind_label} outcome={outcome}"
        );
        result
    }

    fn take_steering_boundary_inner(
        &mut self,
        turn_id: TurnId,
        kind: SteeringBoundaryKind,
        tracer: &Tracer,
    ) -> SteeringBoundaryResult {
        let cancel_requested = self.signals.is_cancel_requested();
        if !self.processing || self.active_turn_id != Some(turn_id) {
            return if kind == SteeringBoundaryKind::Cancelled && cancel_requested {
                SteeringBoundaryResult::Interrupt
            } else {
                SteeringBoundaryResult::None
            };
        }
        match kind {
            SteeringBoundaryKind::Cancelled => {
                if !cancel_requested {
                    return SteeringBoundaryResult::None;
                }
                if self.steering_cancel_turn_id != Some(turn_id) {
                    return SteeringBoundaryResult::Interrupt;
                }
                let messages = self.take_steering_locked(turn_id, tracer);
                if messages.is_empty() {
                    return SteeringBoundaryResult::Interrupt;
                }
                self.steering_cancel_turn_id = None;
                self.signals.clear_for_new_turn();
                SteeringBoundaryResult::ContinueTurn(messages)
            }
            SteeringBoundaryKind::Model | SteeringBoundaryKind::Finalizing => {
                if cancel_requested {
                    return SteeringBoundaryResult::None;
                }
                if self.queued.iter().any(|prompt| {
                    prompt.delivery.active_turn_id() == Some(turn_id) && !Self::same_turn_steering_eligible(prompt)
                }) {
                    return SteeringBoundaryResult::Handoff;
                }
                let messages = self.take_steering_locked(turn_id, tracer);
                if kind == SteeringBoundaryKind::Finalizing && messages.is_empty() {
                    self.direct_steering_closed = true;
                }
                if messages.is_empty() {
                    SteeringBoundaryResult::None
                } else {
                    SteeringBoundaryResult::ContinueTurn(messages)
                }
            }
        }
    }

    fn take_steering_locked(&mut self, turn_id: TurnId, tracer: &Tracer) -> Vec<String> {
        let mut messages = Vec::new();
        self.queued.retain(|prompt| {
            if prompt.delivery.active_turn_id() != Some(turn_id) || !Self::same_turn_steering_eligible(prompt) {
                return true;
            }
            if prompt.steering_receipt.is_some() {
                prompt.mark_steering_applied();
            } else {
                self.events.push(WorkerEvent::AppendUserFeedback(prompt.prompt.clone()));
            }
            messages.push(prompt.prompt.clone());
            false
        });
        if !messages.is_empty() {
            trace_log!(tracer, WORKER_TRACE_SCOPE, "steering consumed count={}", messages.len());
        }
        messages
    }

    /// Takes the next compaction or prompt the worker may start.
    pub fn try_take_next_work(&mut self, tracer: &Tracer) -> Option<WorkItem> {
        if (self.queued.is_empty() && self.queued_context_compaction.is_none())
            || self.turn_start_held
            || self.stop_requested
        {
            return None;
        }
        if let Some(task) = self.queued_context_compaction.take() {
            self.signals.clear_for_new_turn();
            self.processing = true;
            self.active_turn_id = Some(task.turn_id);
            self.active_context_compaction = true;
            if let Some(id) = task.operation_id {
                self.compaction_presentation.running(id, Stage::Preparation);
            }
            return Some(WorkItem::CompactContext(task));
        }
        self.try_take_next_prompt(tracer).map(WorkItem::Prompt)
    }

    /// Marks a directly driven turn as processing.
    pub fn begin_direct_processing(&mut self, turn_id: TurnId) -> bool {
        if self.processing || self.stop_requested {
            return false;
        }
        self.signals.clear_for_new_turn();
        self.processing = true;
        self.active_turn_id = Some(turn_id);
        self.tool_phase_step_id = None;
        self.direct_steering_closed = false;
        true
    }

    /// Takes prompt ownership only on true. Does not cancel an in-flight
    /// operation or fall back to the ordinary FIFO of an ephemeral direct worker.
    pub fn admit_active_steering(
        &mut self,
        mut prompt: QueuedPrompt,
        tracer: &Tracer,
    ) -> Result<bool, EnqueueRefusedError> {
        if !self.processing
            || self.active_turn_id.is_none()
            || self.direct_steering_closed
            || self.stop_requested
            || self.signals.is_cancel_requested()
        {
            return Ok(false);
        }
        prompt.delivery = PromptDelivery::ActiveTurn(self.active_turn_id.expect("active"));
        self.admit_prompt_internal(prompt, false, tracer)?;
        Ok(true)
    }

    #[must_use]
    /// What the surface draws for steering behind the active turn.
    pub fn snapshot_steering_presentation(&self) -> SteeringPresentationSnapshot {
        let steering_count = self
            .queued
            .iter()
            .filter(|prompt| prompt.delivery.is_steering())
            .count();
        SteeringPresentationSnapshot {
            messages: self
                .queued
                .iter()
                .filter(|prompt| prompt.delivery.is_steering())
                .map(|prompt| prompt.prompt.clone())
                .collect(),
            pending_feedback: self
                .events
                .iter()
                .filter_map(|event| match event {
                    WorkerEvent::AppendUserFeedback(text) => Some(text.clone()),
                    _ => None,
                })
                .collect(),
            waits_for_boundary: steering_count > 0 && self.has_steering_wait_boundary(),
        }
    }

    /// Clears queued work while moving between sessions.
    pub fn clear_queued_prompts_for_session_transition(
        &mut self,
        retained_images: &[trogonai_harness_types::chat::ImageAttachment],
        discarder: &dyn trogonai_harness_images::SnapshotDiscarder,
        tracer: &Tracer,
    ) {
        self.clear_queued_prompts(retained_images, discarder, tracer);
        self.queued_history.clear();
        self.queued_context_compaction = None;
        self.active_context_compaction = false;
    }
}

#[cfg(test)]
mod tests;
