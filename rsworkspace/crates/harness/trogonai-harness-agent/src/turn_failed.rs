//! What a turn leaves behind when an attempt failed and the runtime will not ask again.

use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::TurnId;
use trogonai_harness_types::chat::Message;
use trogonai_harness_types::execution::UserTurn;

use crate::checkpoint::StreamProgress;
use crate::finalization::{FinalizationError, TurnFinalizationGuard};
use crate::interruption::{InterruptionRecord, InterruptionRuntime};
use crate::loop_state::{AbandonedToolStart, CommonStopState};
use crate::route_recovery_line::RouteRecoveryLine;
use crate::route_status::{TerminalFailure, terminal_failure_line};
use crate::runtime_deps::RouteRecoverySink;
use crate::tool_presentation::{LifecycleDeliveryFailedError, ProvisionalToolStatuses, ToolLifecycleSink};

/// Everything settling a turn the runtime has given up on needs.
pub struct FailedTurnSeams<'a, 'guard> {
    /// The clock what the turn did is timed against.
    pub clock: &'a dyn Clock,
    /// Where the failure is written down.
    pub tracer: &'a Tracer,
    /// The trace context the failure is written under.
    pub context: TraceContext,
    /// Which turn failed.
    pub turn: TurnId,
    /// The line the turn shows in place of its stream.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// The rows the attempt opened.
    pub rows: &'a mut ProvisionalToolStatuses,
    /// Where a row's ending goes.
    pub lifecycle: &'a dyn ToolLifecycleSink,
    /// What is known about the tools a row could name.
    pub registry: &'a Registry,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// Whether an unfinished turn has already been written down.
    pub record: &'a mut InterruptionRecord,
    /// What the turn had settled on before the failure.
    pub stop_state: &'a mut CommonStopState,
}

/// What the failed attempt had produced by the time it failed.
pub struct FailedAttempt<'a> {
    /// What the model had said.
    pub assistant_source: &'a str,
    /// How far the answer got.
    pub progress: StreamProgress,
    /// Whether recovery had already accounted for a row left unrun.
    pub abandoned: AbandonedToolStart,
    /// What the person had asked for.
    pub user: &'a UserTurn,
    /// The turn so far, which is where the record of what ran comes from.
    pub current_turn_messages: &'a [Message],
}

/// Why a failed turn could not be settled.
#[derive(Debug, thiserror::Error)]
pub enum FailedTurnError {
    /// A row the attempt opened could not be closed.
    #[error(transparent)]
    RowLeftStanding(#[from] LifecycleDeliveryFailedError),
    /// The unfinished turn could not be written down.
    #[error(transparent)]
    NotRecorded(#[from] FinalizationError),
}

/// Settles what a failed attempt left behind.
///
/// Answers whether this call is the one that materialized the turn's ending.
/// A turn already holding an answer it settled on does not write an unfinished
/// one: what it kept is what a person is shown, and the fragment the failed
/// attempt added is kept beside it rather than instead of it. What the model
/// managed is written down as it was written, but a turn whose whole output was
/// whitespace produced nothing worth keeping.
///
/// # Errors
///
/// [`FailedTurnError`] when a row could not be closed, or when the unfinished
/// turn could not be recorded.
pub async fn settle_failed_turn(
    seams: FailedTurnSeams<'_, '_>,
    failure: &TerminalFailure,
    attempt: FailedAttempt<'_>,
) -> Result<bool, FailedTurnError> {
    if let Some(status) = terminal_failure_line(failure) {
        seams.recovery_line.show(seams.statuses, status).await;
    }
    let retained = seams.stop_state.retained_candidate.is_some();
    if retained {
        seams.stop_state.record_latest_partial(attempt.assistant_source);
    }
    if attempt.abandoned.stranded_by(attempt.progress) {
        seams
            .rows
            .finish_unmatched_recovery_starts(seams.lifecycle, seams.registry, seams.turn, &[])?;
    }
    if retained || attempt.assistant_source.trim().is_empty() {
        return Ok(false);
    }
    Ok(seams
        .record
        .persist_failed_partial_once(
            seams.finalization,
            &InterruptionRuntime {
                clock: seams.clock,
                tracer: seams.tracer,
                trace_context: seams.context,
            },
            attempt.user,
            attempt.assistant_source,
            attempt.current_turn_messages,
        )
        .await?)
}

#[cfg(test)]
mod tests;
