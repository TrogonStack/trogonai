//! Where a turn stops and waits for a person.

use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_types::{
    Attempt, ModelFailureDiagnostic, ModelRecoveryRequiredAction, RouteRecoveryKind, RouteRecoveryStatus,
};

use crate::checkpoint::{
    CheckpointNotWrittenError, InterruptedTurn, RecoveryAttempts, RecoveryDecision, RecoveryRoute,
    persist_recovery_checkpoint,
};
use crate::finalization::{
    PromptFinishTrace, PromptOutcome, TurnClosingError, TurnFinalizationGuard, finish_recovery_paused,
};
use crate::recovery::{FailureCause, Strategy, ToolEvidence};
use crate::route_recovery_line::RouteRecoveryLine;
use crate::route_status::recovery_paused;
use crate::runtime_deps::{PendingAnswer, RecoveryCheckpointStore, RouteRecoverySink};
use crate::tool_presentation::{LifecycleDeliveryFailedError, ToolLifecycleSink};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::{PausedRecovery, TurnPresentationOutcome};

/// What the record of a stopped turn says about why it stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PausedTurn {
    /// What the turn was dealing with when it stopped.
    pub cause: FailureCause,
    /// What is known about a call the turn had asked for.
    pub tool_state: ToolEvidence,
    /// What the turn had said before it stopped.
    pub assistant_source: String,
    /// The route its last request went out on.
    pub route: RecoveryRoute,
    /// The request budget as it stood.
    pub attempts: RecoveryAttempts,
    /// What the person has to do before the turn can go on.
    pub required_action: ModelRecoveryRequiredAction,
    /// What a person is told went wrong, when anything said so.
    pub diagnostic: Option<ModelFailureDiagnostic>,
}

/// Everything writing a pause down and ending on it needs.
pub struct PauseSeams<'a, 'guard, 'trace> {
    /// Where a turn that can be taken up again is kept, when there is anywhere.
    pub checkpoints: Option<&'a dyn RecoveryCheckpointStore>,
    /// The clock the record is stamped against.
    pub clock: &'a dyn Clock,
    /// Where the pause is traced.
    pub tracer: &'a Tracer,
    /// The trace context the pause is written under.
    pub context: TraceContext,
    /// Whatever the answer had rendered and not yet shown.
    pub answer: &'a mut dyn PendingAnswer,
    /// The line the turn shows in place of its stream.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
}

/// Why a turn could not stop cleanly.
#[derive(Debug, thiserror::Error)]
pub enum PauseFailedError {
    /// Where the turn stopped could not be written down.
    #[error(transparent)]
    NotWritten(#[from] CheckpointNotWrittenError),
    /// The turn could not be recorded as ended.
    #[error(transparent)]
    NotClosed(#[from] TurnClosingError),
    /// A row the attempt opened could not be closed.
    #[error(transparent)]
    RowLeftStanding(#[from] LifecycleDeliveryFailedError),
}

/// Former name of [`PauseFailedError`].
pub type PauseFailed = PauseFailedError;

/// Writes down where a turn stopped and ends it there.
///
/// The record is written before the turn is ended, so a turn that ends without
/// one is a turn nobody could have resumed rather than one resumed into an
/// ending it already had. What the answer had rendered is shown before the line
/// saying the turn is holding, so a person reads the turn in the order it
/// happened.
///
/// Every pause shows it here.
///
/// The last of the four also skips the record, because a checkpoint written a
/// hundred lines earlier in the same handler already says the same thing. This
/// writes its own, which is that same record.
///
/// # Errors
///
/// [`PauseFailedError`] when the record could not be kept, or when the turn could
/// not be recorded as ended.
pub async fn pause_turn(
    seams: PauseSeams<'_, '_, '_>,
    turn: InterruptedTurn<'_>,
    paused: PausedTurn,
) -> Result<(), PauseFailedError> {
    let attempts = paused.attempts.settled();
    persist_recovery_checkpoint(
        seams.checkpoints,
        seams.clock,
        turn,
        RecoveryDecision {
            cause: paused.cause,
            strategy: Some(Strategy::Pause),
            tool_state: paused.tool_state,
            assistant_source: paused.assistant_source,
            route: paused.route,
            attempts,
        },
        seams.tracer,
        seams.context,
    )
    .await?;
    seams.answer.flush().await;
    seams
        .recovery_line
        .show(
            seams.statuses,
            recovery_paused(
                Attempt::new(attempts.consumed, attempts.limit),
                paused.cause,
                paused.required_action,
                paused.diagnostic,
            ),
        )
        .await;
    finish_recovery_paused(seams.finalization, seams.finish_trace).await?;
    Ok(())
}

/// Everything ending a turn on a surfaced stall needs.
pub struct StalledTurnSeams<'a, 'guard, 'trace> {
    /// Where a durable checkpoint may be cleared.
    pub checkpoints: Option<&'a dyn RecoveryCheckpointStore>,
    /// Whatever the answer had rendered and not yet shown.
    pub answer: &'a mut dyn PendingAnswer,
    /// The line the turn shows in place of its stream.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// Where a row's ending goes.
    pub lifecycle: Option<&'a dyn ToolLifecycleSink>,
    /// What is known about the tools a row could name.
    pub registry: Option<&'a Registry>,
    /// Which turn stalled.
    pub turn: trogonai_harness_types::TurnId,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
}

/// Ends a turn that kept failing at the same progress point.
///
/// # Errors
///
/// [`PauseFailedError`] when a row could not be closed or the turn could not end.
pub async fn finish_recovery_stalled(
    seams: StalledTurnSeams<'_, '_, '_>,
    cause: FailureCause,
    attempt: Attempt,
    diagnostic: ModelFailureDiagnostic,
) -> Result<(), PauseFailedError> {
    if let (Some(lifecycle), Some(registry)) = (seams.lifecycle, seams.registry) {
        seams
            .answer
            .rows()
            .finish_unmatched_recovery_starts(lifecycle, registry, seams.turn, &[])?;
    }
    seams.answer.flush().await;
    seams
        .recovery_line
        .show(
            seams.statuses,
            RouteRecoveryStatus::requiring(
                RouteRecoveryKind::TerminalProviderError(PausedRecovery {
                    attempt,
                    cause: cause.into(),
                    action: None,
                    diagnostic: Some(diagnostic.clone()),
                }),
                ModelRecoveryRequiredAction::SurfaceStall,
            ),
        )
        .await;
    if let Some(store) = seams.checkpoints {
        store.clear().await.ok();
    }
    seams
        .finalization
        .finish(TurnPresentationOutcome::Failed, None, None)
        .await?;
    seams.finish_trace.finish(PromptOutcome::RecoveryStalled);
    Ok(())
}

#[cfg(test)]
mod tests;
