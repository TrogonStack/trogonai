//! What the turn does about an attempt that reached the provider and failed.
//!
//! The deciding is [`crate::attempt_disposition::recovered_attempt_next`]; this
//! is what runs around it.

use std::num::NonZeroU64;
use std::time::Duration;

use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_types::completion::ProviderCompletion;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::{Attempt, Message, ModelFailureDiagnostic, ModelId, ToolCall, ToolName};

use crate::attempt_disposition::{RecoveredAttemptInput, RecoveredAttemptNext, recovered_attempt_next};
use crate::cancelled_rows::{CancelledCall, finish_cancelled_calls};
use crate::checkpoint::{
    CheckpointNotWrittenError, InterruptedTurn, RecoveryAttempts, RecoveryDecision, RecoveryRoute, StreamProgress,
    persist_recovery_checkpoint, persist_terminal_checkpoint,
};
use crate::finalization::{FinalizationError, PromptFinishTrace, TurnFinalizationGuard};
use crate::interruption::{InterruptedTurn as StoppedTurn, InterruptionRecord};
use crate::loop_state::{AbandonedToolStart, CommonStopState, TurnRecoveryPlan};
use crate::prompt_queue::QueuedPrompt;
use crate::prompt_recovery::{clear_recovery_checkpoint_on_user_cancel, restore_prompt_after_terminal_failure};
use crate::recovery::{AttemptState, Delivery, Evidence, FailureCause, OutputEvidence, Strategy, ToolEvidence, decide};
use crate::retry_delay::wait_for_recovery_delay;
use crate::route_recovery_line::RouteRecoveryLine;
use crate::route_status::auto_retry;
use crate::runtime_deps::{FailedPromptRestorer, PendingAnswer, RecoveryCheckpointStore, RouteRecoverySink};
use crate::telemetry::{RouteFailureNext, RouteFailureTrace, trace_route_failure};
use crate::tool_batch::OutputPreparation;
use crate::tool_presentation::{LifecycleDeliveryFailedError, StatusRowContext};
use crate::turn_interrupted::{InterruptSeams, interrupt_turn};
use crate::turn_pause::{
    PauseFailedError, PauseSeams, PausedTurn, StalledTurnSeams, finish_recovery_stalled, pause_turn,
};
use trogonai_harness_permissions::classification::ReviewOrigin;

/// Everything settling an attempt the provider answered needs.
pub struct RecoveredSeams<'a, 'guard, 'trace, 'rows> {
    /// Where a turn that can be taken up again is kept, when there is anywhere.
    pub checkpoints: Option<&'a dyn RecoveryCheckpointStore>,
    /// Where a terminally failed turn's prompt is restored to the composer.
    pub failed_prompt_restorer: Option<&'a dyn FailedPromptRestorer>,
    /// The prompt the turn is answering.
    pub job: &'a QueuedPrompt,
    /// Whether this turn belongs to the root session or a subagent.
    pub origin: ReviewOrigin,
    /// The clock records are stamped against.
    pub clock: &'a dyn Clock,
    /// What a backoff is waited out on.
    pub timer: &'a dyn Timer,
    /// Where the failure is written down.
    pub tracer: &'a Tracer,
    /// The trace context it is written under.
    pub context: TraceContext,
    /// Whether a person has asked the turn to stop.
    pub cancel: &'a CancelToken,
    /// Whatever the answer had rendered and not yet shown.
    pub answer: &'a mut dyn PendingAnswer,
    /// The line the turn shows in place of its stream.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// Where a row's ending goes, and what it says.
    pub row_context: &'a StatusRowContext<'rows>,
    /// How much of a result the transcript keeps.
    pub preparation: OutputPreparation,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
    /// Whether an unfinished turn has already been written down.
    pub record: &'a mut InterruptionRecord,
    /// What the turn had settled on before the failure.
    pub stop_state: &'a mut CommonStopState,
    /// Where the turn stands on recovering, which a retry moves on.
    pub plan: &'a mut TurnRecoveryPlan,
    /// Whether recovery has already left a started call unrun.
    pub abandoned: &'a mut AbandonedToolStart,
    /// The route the request went out on, which giving up on fast mode moves.
    pub route: &'a mut RecoveryRoute,
}

/// What the answer that failed said, and who it belonged to.
pub struct RecoveredFailure<'a> {
    /// Why the attempt did not finish.
    pub cause: FailureCause,
    /// What a person is told went wrong.
    pub diagnostic: ModelFailureDiagnostic,
    /// What is known about a tool the attempt had asked for.
    pub tool: ToolEvidence,
    /// A wait the provider asked for by name.
    pub retry_after: Option<Duration>,
    /// Whether asking again would repeat nothing that already happened.
    pub replay_safe: bool,
    /// What the model had said by the time it failed.
    pub assistant_source: &'a str,
    /// The calls the answer carried, whose rows a stop has to close.
    pub tool_calls: &'a [ToolCall],
    /// The answer itself, when the answer is what failed.
    ///
    /// That is the only place this is set.
    pub answered: Option<FailedAnswer<'a>>,
    /// The model the person chose, which giving up on fast mode falls back to.
    pub selected_model: &'a ModelId,
    /// Which turn was in flight.
    pub turn_id: NonZeroU64,
    /// What the person had asked for.
    pub user: &'a UserTurn,
    /// Everything the turn had said and done.
    pub current_turn_messages: &'a [Message],
    /// The calls that had already come back.
    pub completed_tool_names: &'a [ToolName],
}

/// An answer that came back saying it had failed.
pub struct FailedAnswer<'a> {
    /// What came back.
    pub completion: &'a ProviderCompletion,
    /// How far its stream got before it said so.
    pub progress: StreamProgress,
}

/// Whether the turn goes round again, carries on, or is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterRecoveredAttempt {
    /// The turn spends another of the requests it was allowed.
    Retry,
    /// There is nothing recovery can do, and the caller carries on with what
    /// the attempt actually produced.
    CarryOn,
    /// The turn is over, however it ended.
    Over,
}

/// Why an attempt the provider answered could not be settled.
#[derive(Debug, thiserror::Error)]
pub enum RecoveredAttemptError {
    /// Where the turn stood could not be written down.
    #[error(transparent)]
    NotWritten(#[from] CheckpointNotWrittenError),
    /// The turn could not be stopped cleanly.
    #[error(transparent)]
    NotPaused(#[from] PauseFailedError),
    /// A row the attempt opened could not be closed.
    #[error(transparent)]
    RowLeftStanding(#[from] LifecycleDeliveryFailedError),
    /// The turn could not be recorded as ended.
    #[error(transparent)]
    NotRecorded(#[from] FinalizationError),
}

/// Settles one failed answer, and answers what the turn does next.
///
/// A record is written before the backoff rather than after it, so a turn
/// killed mid-wait can still be taken up again.
///
/// # Errors
///
/// [`RecoveredAttemptError`] when the record could not be kept, a row could not
/// be closed, or the turn could not be recorded as ended.
pub async fn settle_recovered_attempt(
    seams: RecoveredSeams<'_, '_, '_, '_>,
    failure: RecoveredFailure<'_>,
) -> Result<AfterRecoveredAttempt, RecoveredAttemptError> {
    let consumed = seams.plan.attempt + 1;
    let attempts = RecoveryAttempts::new(seams.plan.attempt_limit, consumed);
    let attempt = Attempt::new(consumed, seams.plan.attempt_limit);
    let cancelled = seams.cancel.is_cancelled();
    let track_progress = matches!(
        failure.cause,
        FailureCause::ResponseInterrupted | FailureCause::ProviderUnavailable
    );
    let progress_bytes = failure
        .answered
        .as_ref()
        .map_or(0, |answered| answered.progress.text_bytes);
    let progress = seams
        .plan
        .watchdog
        .observe_failure(seams.clock.now(), track_progress, progress_bytes);
    let recovery_elapsed = seams.plan.watchdog.recovery_elapsed(seams.clock.now());
    let mut evidence = Evidence::new(
        failure.cause,
        Delivery::PossiblySent,
        AttemptState::new(consumed).with_limit(seams.plan.attempt_limit),
    )
    .with_output(if failure.assistant_source.is_empty() {
        OutputEvidence::None
    } else {
        OutputEvidence::Partial
    })
    .with_tool(failure.tool)
    .with_pacing(seams.plan.pacing)
    .with_progress(progress);
    if let Some(elapsed) = recovery_elapsed {
        evidence = evidence.with_recovery_elapsed(elapsed);
    }
    if let Some(wait) = failure.retry_after {
        evidence = evidence.with_retry_after(wait);
    }
    if cancelled {
        evidence = evidence.cancelled();
    }
    let decision = decide(evidence);

    if let Some(answered) = &failure.answered {
        trace_route_failure(
            seams.tracer,
            RouteFailureTrace {
                context: seams.context,
                selected_model: failure.selected_model.as_str(),
                route: seams.route,
                attempt,
                completion: answered.completion,
                progress: answered.progress,
                next: if decision.auto_recovers() {
                    RouteFailureNext::Retrying
                } else {
                    RouteFailureNext::GivingUp
                },
            },
        );
    }

    let route_changed = seams.route.fall_back_from_fast(
        failure.selected_model,
        failure.cause,
        failure.replay_safe,
        seams.tracer,
        seams.context,
    );
    let checkpoint_source = seams
        .stop_state
        .checkpoint_assistant_source(failure.assistant_source)
        .into_owned();

    match recovered_attempt_next(RecoveredAttemptInput {
        decision,
        cancelled,
        delay_completed: true,
    }) {
        RecoveredAttemptNext::Paused(required_action) => {
            if required_action == trogonai_harness_types::ModelRecoveryRequiredAction::SurfaceStall {
                finish_recovery_stalled(
                    StalledTurnSeams {
                        checkpoints: seams.checkpoints,
                        answer: seams.answer,
                        recovery_line: seams.recovery_line,
                        statuses: seams.statuses,
                        lifecycle: Some(seams.row_context.sink),
                        registry: Some(seams.row_context.registry),
                        turn: trogonai_harness_types::TurnId::new(failure.turn_id.get()),
                        finalization: seams.finalization,
                        finish_trace: seams.finish_trace,
                    },
                    failure.cause,
                    attempt,
                    failure.diagnostic,
                )
                .await?;
                restore_prompt_after_terminal_failure(seams.failed_prompt_restorer, seams.job, seams.origin).await;
                return Ok(AfterRecoveredAttempt::Over);
            }
            pause_turn(
                PauseSeams {
                    checkpoints: seams.checkpoints,
                    clock: seams.clock,
                    tracer: seams.tracer,
                    context: seams.context,
                    answer: seams.answer,
                    recovery_line: seams.recovery_line,
                    statuses: seams.statuses,
                    finalization: seams.finalization,
                    finish_trace: seams.finish_trace,
                },
                InterruptedTurn {
                    turn_id: failure.turn_id,
                    user: failure.user.clone(),
                    current_turn_messages: failure.current_turn_messages,
                },
                PausedTurn {
                    cause: failure.cause,
                    tool_state: failure.tool,
                    assistant_source: checkpoint_source,
                    route: seams.route.clone(),
                    attempts,
                    required_action,
                    diagnostic: Some(failure.diagnostic),
                },
            )
            .await?;
            return Ok(AfterRecoveredAttempt::Over);
        }
        RecoveredAttemptNext::CarryOn => return Ok(AfterRecoveredAttempt::CarryOn),
        RecoveredAttemptNext::Retry | RecoveredAttemptNext::Interrupted => {}
    }

    if route_changed && decision.reserve_provider_attempt {
        write_down(&seams, &failure, &checkpoint_source, attempts, decision.strategy).await?;
    }
    let budget_spent = decision.reserve_provider_attempt && attempts.spent() >= attempts.limit;
    if !budget_spent {
        seams
            .recovery_line
            .show(
                seams.statuses,
                auto_retry(attempt, failure.cause, decision, Some(failure.diagnostic.clone())),
            )
            .await;
    }
    let delay_completed =
        budget_spent || wait_for_recovery_delay(seams.clock, seams.timer, seams.cancel, decision.delay).await;

    match recovered_attempt_next(RecoveredAttemptInput {
        decision,
        cancelled: seams.cancel.is_cancelled(),
        delay_completed,
    }) {
        RecoveredAttemptNext::Retry => {
            seams.plan.retrying(decision, failure.cause, failure.tool);
            if seams.plan.abandons_started_tool() {
                seams.abandoned.opened();
            }
            Ok(AfterRecoveredAttempt::Retry)
        }
        RecoveredAttemptNext::Interrupted => {
            persist_terminal_checkpoint(
                seams.checkpoints,
                seams.clock,
                InterruptedTurn {
                    turn_id: failure.turn_id,
                    user: failure.user.clone(),
                    current_turn_messages: failure.current_turn_messages,
                },
                RecoveryDecision {
                    cause: failure.cause,
                    strategy: Some(Strategy::Stop),
                    tool_state: failure.tool,
                    assistant_source: checkpoint_source,
                    route: seams.route.clone(),
                    attempts: attempts.settled(),
                },
                seams.tracer,
                seams.context,
            )
            .await?;
            let cancelled_calls: Vec<CancelledCall> = failure.tool_calls.iter().map(CancelledCall::pending).collect();
            finish_cancelled_calls(
                seams.answer.rows(),
                seams.row_context,
                seams.preparation,
                &cancelled_calls,
            )?;
            interrupt_turn(
                InterruptSeams {
                    clock: seams.clock,
                    tracer: seams.tracer,
                    context: seams.context,
                    recovery_line: seams.recovery_line,
                    statuses: seams.statuses,
                    finalization: seams.finalization,
                    finish_trace: seams.finish_trace,
                    record: seams.record,
                },
                StoppedTurn {
                    user: failure.user,
                    partial_assistant: Some(failure.assistant_source),
                    active_tool_call: None,
                    completed_tool_names: failure.completed_tool_names,
                    current_turn_messages: failure.current_turn_messages,
                    retained_candidate: seams.stop_state.retained_candidate.as_deref(),
                },
            )
            .await?;
            clear_recovery_checkpoint_on_user_cancel(seams.checkpoints).await;
            Ok(AfterRecoveredAttempt::Over)
        }
        RecoveredAttemptNext::Paused(_) | RecoveredAttemptNext::CarryOn => Ok(AfterRecoveredAttempt::CarryOn),
    }
}

/// Writes down where the turn stands, under one strategy.
async fn write_down(
    seams: &RecoveredSeams<'_, '_, '_, '_>,
    failure: &RecoveredFailure<'_>,
    assistant_source: &str,
    attempts: RecoveryAttempts,
    strategy: Strategy,
) -> Result<(), CheckpointNotWrittenError> {
    persist_recovery_checkpoint(
        seams.checkpoints,
        seams.clock,
        InterruptedTurn {
            turn_id: failure.turn_id,
            user: failure.user.clone(),
            current_turn_messages: failure.current_turn_messages,
        },
        RecoveryDecision {
            cause: failure.cause,
            strategy: Some(strategy),
            tool_state: failure.tool,
            assistant_source: assistant_source.to_owned(),
            route: seams.route.clone(),
            attempts,
        },
        seams.tracer,
        seams.context,
    )
    .await
}

#[cfg(test)]
mod tests;
