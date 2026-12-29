//! What the turn does when an attempt came back with no turn at all.

use std::num::NonZeroU64;

use trogonai_harness_contracts::provider::ProviderError;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_host::{CancelToken, Clock, Timer};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::execution::UserTurn;
use trogonai_harness_types::{Attempt, Message, ToolName, TurnId};

use crate::attempt_disposition::{FailedAttemptInput, FailedAttemptNext, failed_attempt_next};
use crate::checkpoint::{
    CheckpointNotWrittenError, InterruptedTurn, RecoveryAttempts, RecoveryDecision, RecoveryRoute, StreamProgress,
    effective_recovery_tool_evidence, paused_required_action, persist_recovery_checkpoint, persist_terminal_checkpoint,
};
use crate::finalization::{
    FailedAnswer, FinalizationError, FinalizationState, PromptFinishTrace, PromptOutcome, TurnFinalizationGuard,
    finish_failed_answer,
};
use crate::gateway_step::{AttemptFailureError, AttemptRecovery, AttemptRecoveryInput, FailedAttemptAccount};
use crate::interruption::{InterruptedTurn as StoppedTurn, InterruptionRecord};
use crate::loop_state::{AbandonedToolStart, CommonStopState, TurnRecoveryPlan};
use crate::prompt_queue::QueuedPrompt;
use crate::prompt_recovery::{clear_recovery_checkpoint_on_user_cancel, restore_prompt_after_terminal_failure};
use crate::recovery::{AttemptState, FailureCause};
use crate::recovery_pause::pause_requested;
use crate::retry_delay::wait_for_recovery_delay;
use crate::route_recovery_line::RouteRecoveryLine;
use crate::route_status::{TerminalEnding, TerminalFailure, auto_retry};
use crate::runtime_deps::{FailedPromptRestorer, PendingAnswer, RecoveryCheckpointStore, RouteRecoverySink};
use crate::telemetry::{StreamErrorTrace, trace_stream_error};
use crate::tool_presentation::{LifecycleDeliveryFailedError, ToolLifecycleSink};
use crate::turn_failed::{self, FailedTurnError, FailedTurnSeams, settle_failed_turn};
use crate::turn_interrupted::{InterruptSeams, interrupt_turn};
use crate::turn_pause::{PauseFailedError, PauseSeams, PausedTurn, pause_turn};
use trogonai_harness_permissions::classification::ReviewOrigin;

/// Everything settling a failed attempt needs.
pub struct FailedAttemptSeams<'a, 'guard, 'trace> {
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
    /// Whether a person has asked the turn to hold rather than stop.
    pub pause: Option<&'a CancelToken>,
    /// Whether a person has asked the turn to stop.
    pub cancel: &'a CancelToken,
    /// Whatever the answer had rendered and not yet shown.
    pub answer: &'a mut dyn PendingAnswer,
    /// The line the turn shows in place of its stream.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// Where a row's ending goes.
    pub lifecycle: &'a dyn ToolLifecycleSink,
    /// What is known about the tools a row could name.
    pub registry: &'a Registry,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
    /// Whether an unfinished turn has already been written down.
    pub record: &'a mut InterruptionRecord,
    /// What the turn had settled on before the failure.
    pub stop_state: &'a mut CommonStopState,
    /// What the failed turn has spent so far.
    pub summary: &'a crate::telemetry::TurnSummaryAccumulator,
    /// Where the turn stands on recovering, which a retry moves on.
    pub plan: &'a mut TurnRecoveryPlan,
    /// Whether recovery has already left a started call unrun.
    pub abandoned: &'a mut AbandonedToolStart,
}

/// What the attempt that failed had produced, and who it belonged to.
pub struct FailedAttemptFacts<'a> {
    /// What went wrong.
    pub failure: &'a AttemptFailureError,
    /// What was retried as often as it may be, when that is why the turn ends.
    pub exhausted: Option<FailureCause>,
    /// How far the answer got before it did.
    pub progress: StreamProgress,
    /// What the model had said by then.
    pub assistant_source: &'a str,
    /// Which turn was in flight.
    pub turn_id: NonZeroU64,
    /// What the person had asked for.
    pub user: &'a UserTurn,
    /// Everything the turn had said and done.
    pub current_turn_messages: &'a [Message],
    /// The calls that had already come back.
    pub completed_tool_names: &'a [ToolName],
    /// The route the failed request went out on.
    pub route: &'a RecoveryRoute,
}

/// Whether the turn goes round again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterFailedAttempt {
    /// The turn spends another of the requests it was allowed.
    Retry,
    /// The turn is over, however it ended.
    Over,
}

/// Why a failed attempt could not be settled.
#[derive(Debug, thiserror::Error)]
pub enum FailedAttemptError {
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
    /// What the failed turn left behind could not be settled.
    #[error(transparent)]
    NotSettled(#[from] FailedTurnError),
}

/// Settles one failed attempt, and answers whether the turn asks again.
///
/// Writing the decision down before waiting is what lets a person resume a turn that was killed
/// mid-backoff.
///
/// # Errors
///
/// [`FailedAttemptError`] when the record could not be kept, a row could not be
/// closed, or the turn could not be recorded as ended.
pub async fn settle_failed_attempt(
    seams: FailedAttemptSeams<'_, '_, '_>,
    facts: FailedAttemptFacts<'_>,
) -> Result<AfterFailedAttempt, FailedAttemptError> {
    let account =
        FailedAttemptAccount::of(facts.failure, seams.plan.attempt as usize, seams.plan.cause).after(facts.progress);
    let tool = effective_recovery_tool_evidence(seams.plan.tool_evidence, None, facts.progress);
    let consumed = u32::try_from(account.consumed_attempts()).unwrap_or(u32::MAX);
    let attempts = RecoveryAttempts::new(seams.plan.attempt_limit, consumed);
    let attempt = Attempt::new(consumed, seams.plan.attempt_limit);
    let checkpoint_source = seams
        .stop_state
        .checkpoint_assistant_source(facts.assistant_source)
        .into_owned();

    if pause_requested(seams.pause) {
        return pause_on(
            seams,
            &facts,
            PausedTurn {
                cause: account.cause(),
                tool_state: tool,
                assistant_source: checkpoint_source,
                route: facts.route.clone(),
                attempts,
                required_action: paused_required_action(tool),
                diagnostic: Some(account.diagnostic().clone()),
            },
        )
        .await;
    }

    let cancelled = seams.cancel.is_cancelled();
    let track_progress = matches!(
        account.cause(),
        FailureCause::ResponseInterrupted
            | FailureCause::ProviderUnavailable
            | FailureCause::ConnectivityLost
            | FailureCause::ProviderStreamTimeout
    );
    let exchange_progress =
        seams
            .plan
            .watchdog
            .observe_failure(seams.clock.now(), track_progress, facts.progress.text_bytes);
    let recovery_elapsed = seams.plan.watchdog.recovery_elapsed(seams.clock.now());
    let recovery = AttemptRecovery::of(
        &account,
        AttemptRecoveryInput {
            progress: facts.progress,
            attempts: AttemptState::new(consumed).with_limit(seams.plan.attempt_limit),
            pacing: seams.plan.pacing,
            tool,
            recovering: seams.plan.strategy,
            cancelled,
            exchange_progress,
            recovery_elapsed,
        },
    );
    trace_stream_error(
        seams.tracer,
        StreamErrorTrace {
            context: seams.context,
            diagnostic: account.diagnostic(),
            cancelled,
            attempt,
            progress: facts.progress,
            recovery: recovery.decision().strategy,
            replay_safe: recovery.replay_safe(),
            retrying: recovery.will_auto_retry(),
        },
    );

    if seams.stop_state.retained_candidate.is_some() {
        seams.stop_state.record_latest_partial(facts.assistant_source);
    }
    persist_recovery_checkpoint(
        seams.checkpoints,
        seams.clock,
        InterruptedTurn {
            turn_id: facts.turn_id,
            user: facts.user.clone(),
            current_turn_messages: facts.current_turn_messages,
        },
        RecoveryDecision {
            cause: account.cause(),
            strategy: Some(recovery.decision().strategy),
            tool_state: tool,
            assistant_source: checkpoint_source.clone(),
            route: facts.route.clone(),
            attempts,
        },
        seams.tracer,
        seams.context,
    )
    .await?;

    let budget_spent = recovery.decision().reserve_provider_attempt && attempts.spent() >= attempts.limit;
    if recovery.will_auto_retry() && !budget_spent {
        seams
            .recovery_line
            .show(
                seams.statuses,
                auto_retry(
                    attempt,
                    account.cause(),
                    recovery.decision(),
                    Some(account.diagnostic().clone()),
                ),
            )
            .await;
    }
    let delay_completed = !recovery.will_auto_retry()
        || budget_spent
        || wait_for_recovery_delay(seams.clock, seams.timer, seams.cancel, recovery.decision().delay).await;

    match failed_attempt_next(FailedAttemptInput {
        recovery,
        tool,
        pause_requested: pause_requested(seams.pause),
        cancelled: seams.cancel.is_cancelled(),
        delay_completed,
    }) {
        FailedAttemptNext::Paused(required_action) => {
            pause_on(
                seams,
                &facts,
                PausedTurn {
                    cause: account.cause(),
                    tool_state: tool,
                    assistant_source: checkpoint_source,
                    route: facts.route.clone(),
                    attempts,
                    required_action,
                    diagnostic: Some(account.diagnostic().clone()),
                },
            )
            .await
        }
        FailedAttemptNext::Interrupted => {
            persist_terminal_checkpoint(
                seams.checkpoints,
                seams.clock,
                InterruptedTurn {
                    turn_id: facts.turn_id,
                    user: facts.user.clone(),
                    current_turn_messages: facts.current_turn_messages,
                },
                RecoveryDecision {
                    cause: account.cause(),
                    strategy: Some(crate::recovery::Strategy::Stop),
                    tool_state: tool,
                    assistant_source: checkpoint_source,
                    route: facts.route.clone(),
                    attempts: attempts.settled(),
                },
                seams.tracer,
                seams.context,
            )
            .await?;
            seams.answer.rows().finish_tracked_cancelled(
                seams.lifecycle,
                seams.registry,
                TurnId::new(facts.turn_id.get()),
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
                    user: facts.user,
                    partial_assistant: Some(facts.assistant_source),
                    active_tool_call: None,
                    completed_tool_names: facts.completed_tool_names,
                    current_turn_messages: facts.current_turn_messages,
                    retained_candidate: seams.stop_state.retained_candidate.as_deref(),
                },
            )
            .await?;
            clear_recovery_checkpoint_on_user_cancel(seams.checkpoints).await;
            Ok(AfterFailedAttempt::Over)
        }
        FailedAttemptNext::Retry => {
            seams.plan.retrying(recovery.decision(), account.cause(), tool);
            if seams.plan.abandons_started_tool() {
                seams.abandoned.opened();
            }
            Ok(AfterFailedAttempt::Retry)
        }
        FailedAttemptNext::Terminal => {
            let stalled = recovery.decision().required_action == crate::recovery::RequiredAction::SurfaceStall;
            let diagnostic = match facts.failure {
                AttemptFailureError::Provider { error, .. } => {
                    let detail: &str = match error {
                        ProviderError::Unauthorized(detail)
                        | ProviderError::BadRequest(detail)
                        | ProviderError::Malformed(detail)
                        | ProviderError::Upstream { message: detail, .. }
                        | ProviderError::Transport { message: detail, .. } => detail.as_str(),
                        ProviderError::OutcomeUnknown(_) => &error.to_string(),
                        ProviderError::QuotaExhausted => {
                            "provider quota exhausted; check account billing and quota before retrying"
                        }
                        ProviderError::RateLimited { .. } | ProviderError::Cancelled => "",
                    };
                    crate::failure_diagnostic::external_failure_diagnostic(detail, account.diagnostic().as_str())
                }
                AttemptFailureError::Cancelled => account.diagnostic().clone(),
            };
            seams.answer.flush().await;
            let outcome = if stalled {
                PromptOutcome::RecoveryStalled
            } else if matches!(
                facts.failure,
                AttemptFailureError::Provider {
                    error: ProviderError::OutcomeUnknown(_),
                    ..
                }
            ) {
                PromptOutcome::ProviderOutcomeUnknown
            } else {
                PromptOutcome::ProviderError
            };
            seams.finish_trace.finish(outcome);
            let materialized = settle_failed_turn(
                FailedTurnSeams {
                    clock: seams.clock,
                    tracer: seams.tracer,
                    context: seams.context,
                    turn: TurnId::new(facts.turn_id.get()),
                    recovery_line: seams.recovery_line,
                    statuses: seams.statuses,
                    rows: seams.answer.rows(),
                    lifecycle: seams.lifecycle,
                    registry: seams.registry,
                    finalization: seams.finalization,
                    record: seams.record,
                    stop_state: seams.stop_state,
                },
                &TerminalFailure {
                    ending: if stalled {
                        TerminalEnding::Stalled(account.cause())
                    } else {
                        facts
                            .exhausted
                            .map_or(TerminalEnding::GaveUp, TerminalEnding::Exhausted)
                    },
                    transport_diagnosed: account.transport_diagnosed(),
                    replay_safe: recovery.replay_safe(),
                    progress: facts.progress,
                    attempt,
                    diagnostic: Some(diagnostic.clone()),
                },
                turn_failed::FailedAttempt {
                    assistant_source: facts.assistant_source,
                    progress: facts.progress,
                    abandoned: *seams.abandoned,
                    user: facts.user,
                    current_turn_messages: facts.current_turn_messages,
                },
            )
            .await?;
            if !materialized && seams.finalization.state() == FinalizationState::Open {
                let assistant_text = if facts.assistant_source.trim().is_empty() {
                    if stalled {
                        "Recovery stopped after repeated attempts produced no new observable response. Retry when the connection or request has changed."
                            .to_owned()
                    } else {
                        format!(
                            "The provider attempt failed: {}. Check the request and provider configuration before retrying.",
                            diagnostic.as_str()
                        )
                    }
                } else {
                    facts.assistant_source.to_owned()
                };
                finish_failed_answer(
                    seams.finalization,
                    seams.clock,
                    seams.stop_state,
                    seams.summary,
                    seams.finish_trace,
                    FailedAnswer {
                        user: facts.user.clone(),
                        assistant_text,
                        current_turn_messages: facts.current_turn_messages,
                        trace_outcome: outcome,
                    },
                )
                .await?;
            }
            let cleared = match seams.checkpoints {
                Some(store) => store.clear().await.map_err(CheckpointNotWrittenError::from),
                None => Ok(()),
            };
            restore_prompt_after_terminal_failure(seams.failed_prompt_restorer, seams.job, seams.origin).await;
            cleared?;
            Ok(AfterFailedAttempt::Over)
        }
    }
}

/// Stops the turn where it stands.
///
/// The two endings that pause differ only in what they tell a person to do, so
/// the rest of the pause is written once.
async fn pause_on(
    seams: FailedAttemptSeams<'_, '_, '_>,
    facts: &FailedAttemptFacts<'_>,
    paused: PausedTurn,
) -> Result<AfterFailedAttempt, FailedAttemptError> {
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
            turn_id: facts.turn_id,
            user: facts.user.clone(),
            current_turn_messages: facts.current_turn_messages,
        },
        paused,
    )
    .await?;
    Ok(AfterFailedAttempt::Over)
}

#[cfg(test)]
mod tests;
