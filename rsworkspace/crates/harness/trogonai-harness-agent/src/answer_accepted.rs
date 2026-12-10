//! What a turn does with the answer it finally got.

use std::borrow::Cow;

use trogonai_harness_host::trace::{TraceContext, Tracer};
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::{Attempt, FinishReason, Message, ToolCall, TurnId};

use crate::loop_state::{AbandonedToolStart, TurnLoopState};
use crate::provider_calls::{RemainingAnswer, filter_materialized_provider_calls};
use crate::route_recovery_line::RouteRecoveryLine;
use crate::route_status::auto_recovered;
use crate::runtime_deps::RouteRecoverySink;
use crate::tool_presentation::{LifecycleDeliveryFailedError, ProvisionalToolStatuses, ToolLifecycleSink};

use crate::constants::AGENT_TRACE_SCOPE;

/// An answer with the calls the turn had already run taken out of it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettledCalls<'calls> {
    /// What is left to act on, borrowed when nothing was dropped.
    pub calls: Cow<'calls, [ToolCall]>,
    /// What is left of the answer those calls arrived in.
    pub remaining: RemainingAnswer,
}

/// The answer the provider sent, once the turn's own record is applied to it.
///
/// A recovery attempt asks the model to redo work, and a model that obliges
/// asks for calls the turn has already run. Running them again is running them
/// twice, so they come out here, and what is left of the answer without them is
/// [`RemainingAnswer`].
#[must_use]
pub fn settle_provider_calls<'calls>(
    current_turn_messages: &[Message],
    calls: &'calls [ToolCall],
    finish_reason: Option<FinishReason>,
    streamed_text: &str,
    tracer: &Tracer,
    context: TraceContext,
) -> SettledCalls<'calls> {
    let filtered = filter_materialized_provider_calls(current_turn_messages, calls);
    let remaining = filtered.leaves(finish_reason, streamed_text);
    if filtered.removed > 0 {
        let tool_call_count = filtered.removed;
        trogonai_harness_host::trace_event!(
            tracer,
            AGENT_TRACE_SCOPE,
            "provider_tool_recovery_duplicate_suppressed",
            context,
            "tool_call_count={tool_call_count}"
        );
    }
    SettledCalls {
        calls: filtered.calls,
        remaining,
    }
}

/// Everything putting the failures behind an accepted answer away needs.
pub struct AcceptedAnswerSeams<'a> {
    /// Which turn the rows belong to.
    pub turn: TurnId,
    /// The line the turn had up in place of its stream.
    pub recovery_line: &'a mut RouteRecoveryLine,
    /// Where that line goes.
    pub statuses: &'a dyn RouteRecoverySink,
    /// The rows an earlier attempt opened.
    pub rows: &'a mut ProvisionalToolStatuses,
    /// Where a row's ending goes.
    pub lifecycle: &'a dyn ToolLifecycleSink,
    /// What is known about the tools a row could name.
    pub registry: &'a Registry,
}

/// Puts away everything the failures behind an accepted answer left standing.
///
/// A row an abandoned attempt opened is closed unless this answer asks for it
/// again, and so is a row this answer's stream opened for a call the answer
/// then dropped. A turn that got here by recovering says so, once, on the line it had
/// been failing on. And the plan itself goes back to where a turn that never
/// failed would be, because the next failure is judged on its own.
///
/// # Errors
///
/// [`LifecycleDeliveryFailedError`] when a row's ending could not be published,
/// which leaves that row standing.
pub async fn accept_answer(
    seams: AcceptedAnswerSeams<'_>,
    state: &mut TurnLoopState,
    abandoned: AbandonedToolStart,
    calls: &[ToolCall],
) -> Result<(), LifecycleDeliveryFailedError> {
    abandoned.matched(seams.rows, seams.lifecycle, seams.registry, seams.turn, calls)?;
    seams
        .rows
        .finish_dropped_starts(seams.lifecycle, seams.registry, seams.turn, calls)?;
    if state.recovery.strategy.is_some() {
        let attempt = Attempt::new(state.recovery.attempt + 1, state.recovery.attempt_limit);
        seams.recovery_line.show(seams.statuses, auto_recovered(attempt)).await;
    }
    state.recovered();
    Ok(())
}

#[cfg(test)]
mod tests;
