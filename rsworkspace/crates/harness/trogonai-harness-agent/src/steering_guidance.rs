//! Steering messages appended inside an open turn.

use trogonai_harness_types::{Message, ModelFailureDiagnostic, ProviderReplay};

use crate::finalization::{FinalizationError, PromptFinishTrace, PromptOutcome, TurnFinalizationGuard};
use crate::interruption::{InterruptedTurn, InterruptionRecord, InterruptionRuntime};
use crate::loop_state::CommonStopState;
use crate::prompt_queue::{SteeringBoundaryKind, SteeringBoundaryResult};
use crate::recovery::{FailureCause, RetryPacing, Strategy, ToolEvidence};
use trogonai_harness_permissions::classification::ReviewOrigin;

use crate::runtime_execution_memory::{parent_steering_message, steering_message};

/// What one steering boundary observation decided.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SteeringBoundaryAction {
    /// Nothing pending; the caller proceeds with its normal flow.
    None,
    /// Guidance was appended to the within-turn suffix; the caller must
    /// continue the turn so the model receives it.
    Continued,
    /// The queued prompt cannot join this turn; the caller finishes the turn
    /// for a handoff or lets the prompt run as the next turn.
    Handoff,
}

/// Observes one steering boundary and drains any guidance into the turn suffix.
///
/// Handoff is only classified here; finishing the turn is the caller's decision.
pub fn observe_steering_boundary(
    boundaries: &mut dyn SteeringBoundarySource,
    within_turn_suffix: &mut Vec<Message>,
    turn_id: u64,
    origin: ReviewOrigin,
    kind: SteeringBoundaryKind,
) -> SteeringBoundaryAction {
    match boundaries.take_steering_boundary(turn_id, kind) {
        SteeringBoundaryResult::ContinueTurn(guidance) => {
            append_steering_guidance(within_turn_suffix, &guidance, origin);
            SteeringBoundaryAction::Continued
        }
        SteeringBoundaryResult::Handoff => SteeringBoundaryAction::Handoff,
        SteeringBoundaryResult::None | SteeringBoundaryResult::Interrupt => SteeringBoundaryAction::None,
    }
}

/// Everything ending a turn for steering handoff needs.
pub struct SteeringHandoffSeams<'a, 'guard, 'trace> {
    /// The clock what the turn did is timed against.
    pub clock: &'a dyn trogonai_harness_host::Clock,
    /// Where the stop is written down.
    pub tracer: &'a trogonai_harness_host::trace::Tracer,
    /// The trace context the stop is written under.
    pub context: trogonai_harness_host::trace::TraceContext,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
    /// Whether the stop has already been written down.
    pub record: &'a mut InterruptionRecord,
}

/// Ends the turn so queued steering can run as its own turn.
///
/// # Errors
///
/// [`FinalizationError`] when the interrupted turn could not be persisted.
pub async fn finish_steering_handoff(
    seams: SteeringHandoffSeams<'_, '_, '_>,
    turn: InterruptedTurn<'_>,
    stop_state: &CommonStopState,
) -> Result<(), FinalizationError> {
    let _ = stop_state;
    seams
        .record
        .persist_interrupted_once(
            seams.finalization,
            &InterruptionRuntime {
                clock: seams.clock,
                tracer: seams.tracer,
                trace_context: seams.context,
            },
            turn,
        )
        .await?;
    seams.finish_trace.finish(PromptOutcome::SteeringHandoff);
    Ok(())
}

/// Where a running turn reads steering that arrived during the turn.
pub trait SteeringBoundarySource {
    /// Takes steering waiting at one model or cancel boundary.
    fn take_steering_boundary(&mut self, turn_id: u64, kind: SteeringBoundaryKind) -> SteeringBoundaryResult;

    /// Gathers guidance from outside the session just before a model or
    /// finalizing boundary is taken, such as context a host hook returns.
    ///
    /// Whatever it queues is taken by the [`Self::take_steering_boundary`]
    /// that follows. It never fails the turn: a source that cannot gather
    /// anything queues nothing.
    fn prepare_steering_boundary(
        &mut self,
        turn_id: u64,
        kind: SteeringBoundaryKind,
    ) -> futures_util::future::LocalBoxFuture<'_, ()> {
        let _ = (turn_id, kind);
        Box::pin(std::future::ready(()))
    }

    /// Opens one model call that steering may cut short while it replies.
    ///
    /// The returned token stops only this call. It is separate from the turn's
    /// cancellation, so an interrupted reply leaves the turn running.
    fn open_model_call(&mut self, turn_id: u64) -> Option<ModelCallInterrupt> {
        let _ = turn_id;
        None
    }

    /// The open model call announced a tool call, so steering waits from here.
    fn tool_call_announced(&mut self) {}

    /// The open model call ended, and any interrupt it did not observe is released.
    fn close_model_call(&mut self) {}
}

/// Stops one model call so steering can join the turn while it replies.
#[derive(Debug, Clone, Default)]
pub struct ModelCallInterrupt(trogonai_harness_host::CancelToken);

impl ModelCallInterrupt {
    /// An interrupt nobody has claimed yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Claims the interrupt for steering that arrived during the reply.
    pub fn claim(&self) {
        self.0.cancel();
    }

    /// Whether steering claimed the interrupt.
    #[must_use]
    pub fn is_claimed(&self) -> bool {
        self.0.is_cancelled()
    }

    /// The token the model call is raced against.
    #[must_use]
    pub fn token(&self) -> &trogonai_harness_host::CancelToken {
        &self.0
    }
}

/// Appends steering guidance as user messages in the turn suffix.
pub fn append_steering_guidance(within_turn_suffix: &mut Vec<Message>, guidance: &[String], origin: ReviewOrigin) {
    for text in guidance {
        let content = if origin == ReviewOrigin::Subagent {
            parent_steering_message(text)
        } else {
            steering_message(text)
        };
        within_turn_suffix.push(Message::user(content));
    }
}

/// Appends one assistant message and any steering that arrived at a boundary.
///
/// Returns whether steering was consumed.
pub fn append_pending_steering_after_assistant(
    boundaries: &mut dyn SteeringBoundarySource,
    within_turn_suffix: &mut Vec<Message>,
    turn_id: u64,
    assistant_text: &str,
    provider_replay: Option<ProviderReplay>,
    origin: ReviewOrigin,
    boundary_kind: SteeringBoundaryKind,
) -> bool {
    let guidance = match boundaries.take_steering_boundary(turn_id, boundary_kind) {
        SteeringBoundaryResult::ContinueTurn(messages) => messages,
        SteeringBoundaryResult::None | SteeringBoundaryResult::Handoff | SteeringBoundaryResult::Interrupt => {
            return false;
        }
    };

    within_turn_suffix.push(Message::Assistant {
        content: Some(assistant_text.to_owned()),
        tool_calls: Vec::new(),
        provider_replay,
        standalone_response: false,
    });
    append_steering_guidance(within_turn_suffix, &guidance, origin);
    true
}

/// Appends optional assistant text and steering that arrived at a cancel boundary.
///
/// Returns whether steering was consumed.
pub fn append_immediate_steering_after_cancel(
    boundaries: &mut dyn SteeringBoundarySource,
    within_turn_suffix: &mut Vec<Message>,
    turn_id: u64,
    assistant_text: &str,
) -> bool {
    let guidance = match boundaries.take_steering_boundary(turn_id, SteeringBoundaryKind::Cancelled) {
        SteeringBoundaryResult::ContinueTurn(messages) => messages,
        SteeringBoundaryResult::None | SteeringBoundaryResult::Handoff | SteeringBoundaryResult::Interrupt => {
            return false;
        }
    };

    if !assistant_text.is_empty() {
        within_turn_suffix.push(Message::assistant(Some(assistant_text.to_owned()), Vec::new()));
    }
    append_steering_guidance(within_turn_suffix, &guidance, ReviewOrigin::Root);
    true
}

/// Clears recovery state after immediate steering consumed a cancel boundary.
pub fn reset_recovery_after_immediate_steering(
    latest_diagnostic: &mut Option<ModelFailureDiagnostic>,
    strategy: &mut Option<Strategy>,
    cause: &mut FailureCause,
    pacing: &mut RetryPacing,
    tool_evidence: &mut ToolEvidence,
) {
    *latest_diagnostic = None;
    *strategy = None;
    *cause = FailureCause::TransportInterrupted;
    *pacing = RetryPacing::Idle;
    *tool_evidence = ToolEvidence::None;
}

#[cfg(test)]
mod tests;
