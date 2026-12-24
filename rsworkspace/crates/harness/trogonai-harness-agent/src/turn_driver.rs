//! Making sure a turn ends exactly once, however it stopped running.

use trogonai_harness_host::Clock;
use trogonai_harness_types::TurnPresentationOutcome;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::execution::UserTurn;

use crate::finalization::{
    FailedAnswer, FinalizationError, FinalizationState, PromptFinishTrace, PromptOutcome, TurnFinalizationGuard,
    finalize_retained_candidate_failure, finish_execution_only_failure_if_needed,
};
use crate::loop_state::CommonStopState;
use crate::telemetry::TurnSummaryAccumulator;

/// How a turn that ended without recording itself should be recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnrecordedTurn {
    /// The loop returned with nothing left to do.
    Completed,
    /// The loop returned an error no ending covered.
    Failed,
}

impl UnrecordedTurn {
    /// How the session says it.
    const fn outcome(self) -> TurnPresentationOutcome {
        match self {
            Self::Completed => TurnPresentationOutcome::Completed,
            Self::Failed => TurnPresentationOutcome::Failed,
        }
    }
}

/// Records a turn that stopped running without recording itself.
///
/// A turn that already ended is left alone rather than ended a second time, so
/// the ordinary case does not go through the guard's duplicate-ending trace.
///
/// # Errors
///
/// [`FinalizationError`] when the turn could not be recorded as ended.
pub async fn close_unrecorded_turn(
    finalization: &mut TurnFinalizationGuard<'_>,
    ended: UnrecordedTurn,
) -> Result<(), FinalizationError> {
    if finalization.state() != FinalizationState::Open {
        return Ok(());
    }
    finalization.finish(ended.outcome(), None, None).await?;
    Ok(())
}

/// What a turn that failed mid-loop has to show for itself.
pub struct AbandonedTurn<'a> {
    /// What the user asked.
    pub user: UserTurn,
    /// What the turn had said and done by the time the loop gave up.
    pub current_turn_messages: &'a [Message],
}

/// Ends a turn whose loop failed, on whatever it had to show.
///
/// A turn that failed after the model had written something visible ends on that text; a turn
/// with no text but a record of what it ran ends on the record; and a turn with neither is left
/// for the caller, which ends it as failed and unexplained.
///
/// A turn already building its final answer is not interrupted here, because
/// the answer it is building is the ending, and a turn already ended is not
/// ended again.
///
/// # Errors
///
/// [`FinalizationError`] when what the turn did could not be read back, or when
/// the turn could not be ended.
pub async fn settle_abandoned_turn(
    finalization: &mut TurnFinalizationGuard<'_>,
    clock: &dyn Clock,
    stop: &mut CommonStopState,
    summary: &TurnSummaryAccumulator,
    finish_trace: &mut PromptFinishTrace<'_>,
    abandoned: AbandonedTurn<'_>,
) -> Result<(), FinalizationError> {
    if stop.terminal_materializing || finalization.state() != FinalizationState::Open {
        return Ok(());
    }
    if stop.retained_candidate.is_some() {
        return finalize_retained_candidate_failure(
            finalization,
            clock,
            stop,
            summary,
            finish_trace,
            abandoned.user,
            abandoned.current_turn_messages,
        )
        .await;
    }
    finish_execution_only_failure_if_needed(
        finalization,
        clock,
        stop,
        summary,
        finish_trace,
        FailedAnswer {
            user: abandoned.user,
            assistant_text: String::new(),
            current_turn_messages: abandoned.current_turn_messages,
            trace_outcome: PromptOutcome::Error,
        },
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests;
