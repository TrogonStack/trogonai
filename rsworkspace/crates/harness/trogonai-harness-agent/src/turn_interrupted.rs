//! Where a turn stops because a person stopped it.

use trogonai_harness_host::Clock;
use trogonai_harness_host::trace::{TraceContext, Tracer};

use crate::finalization::{FinalizationError, PromptFinishTrace, PromptOutcome, TurnFinalizationGuard};
use crate::interruption::{InterruptedTurn, InterruptionRecord, InterruptionRuntime};
use crate::route_recovery_line::RouteRecoveryLine;
use crate::runtime_deps::RouteRecoverySink;
use crate::telemetry::trace_cancel_observed;

/// Everything ending a stopped turn needs.
pub struct InterruptSeams<'a, 'guard, 'trace> {
    /// The clock what the turn did is timed against.
    pub clock: &'a dyn Clock,
    /// Where the stop is written down.
    pub tracer: &'a Tracer,
    /// The trace context the stop is written under.
    pub context: TraceContext,
    /// The line the turn was showing in place of its stream, if it showed one.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// The one thing allowed to end this turn.
    pub finalization: &'a mut TurnFinalizationGuard<'guard>,
    /// The one line the turn writes about how it ended.
    pub finish_trace: &'a mut PromptFinishTrace<'trace>,
    /// Whether the stop has already been written down.
    pub record: &'a mut InterruptionRecord,
}

/// Ends a turn a person stopped.
///
/// Answers whether this call is the one that materialized the ending, which is
/// what tells a caller not to end the turn some other way as well.
///
/// The line about a route that was failing comes down first, because a turn
/// that has ended is not still trying anything, and a line left up says it is.
///
/// # Errors
///
/// [`FinalizationError`] when what ran could not be read back, when the turn
/// could not be ended, or when the history would not take it.
pub async fn interrupt_turn(
    seams: InterruptSeams<'_, '_, '_>,
    turn: InterruptedTurn<'_>,
) -> Result<bool, FinalizationError> {
    trace_cancel_observed(seams.tracer, seams.context, turn.active_tool_call.is_some());
    seams.recovery_line.take_down(seams.statuses).await;
    let materialized = seams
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
    seams.finish_trace.finish(PromptOutcome::Interrupted);
    Ok(materialized)
}

#[cfg(test)]
mod tests;
