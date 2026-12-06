//! Cancelling the turn that is currently drawing, from a keystroke.

use trogonai_harness_host::trace::TraceContext;
use trogonai_harness_host::{Tracer, trace_event, trace_log};
use trogonai_harness_session::interrupted_turn_notice;
use trogonai_harness_types::SemanticNotice;
use trogonai_harness_types::history::InterruptedTerminalReason;
use trogonai_harness_types::lifecycle::{StreamState, ToolActivityKind};

use crate::constants::{INPUT_TRACE_SCOPE, INTERRUPT_TRACE_SCOPE};

use crate::worker_work::ContextCompactionStatus;

/// What an interrupt would cancel when nothing else is active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CancellationTarget {
    /// Nothing is active enough to cancel.
    None,
    /// A model turn is streaming.
    AgentTurn,
    /// Manual context compaction is queued or running.
    ContextCompaction,
}

/// Chooses what an interrupt would cancel, matching `cancellationTarget`.
#[must_use]
pub fn cancellation_target(stream_active: bool, compaction_status: ContextCompactionStatus) -> CancellationTarget {
    if stream_active {
        return CancellationTarget::AgentTurn;
    }
    match compaction_status {
        ContextCompactionStatus::Idle => CancellationTarget::None,
        ContextCompactionStatus::Queued | ContextCompactionStatus::Running => CancellationTarget::ContextCompaction,
    }
}

/// Application behavior the interrupt coordinator needs.
pub trait InterruptTarget {
    /// An error raised while writing a domain notice or opening queue review.
    type Error;

    /// Tracing for the cancel path.
    fn tracer(&self) -> &Tracer;

    /// The stream the surface is currently drawing.
    fn stream(&self) -> &StreamState;

    /// Clears the live stream after a cancel that should drop it.
    fn clear_stream(&mut self);

    /// Whether the worker has already been asked to stop.
    fn is_cancel_requested(&self) -> bool;

    /// How many prompts are waiting behind the one in flight.
    fn queued_prompt_count(&self) -> usize;

    /// Stops the turn without opening a queue review.
    fn request_cancel(&mut self);

    /// Cancels the turn and, when the app has a review snapshot, opens it.
    ///
    /// Implementors without one should cancel the worker and return `Ok(false)`.
    ///
    /// # Errors
    ///
    /// Returns a review failure that prevents the cancel from finishing.
    fn request_cancel_opening_queue(&mut self) -> Result<bool, Self::Error> {
        self.request_cancel();
        Ok(false)
    }

    /// Whether a model-connectivity wait is currently blocking the worker.
    fn is_connectivity_wait_active(&self) -> bool {
        false
    }

    /// Asks a connectivity wait to stop retrying.
    fn request_recovery_pause(&mut self) {}

    /// How many tool-status rows the shell currently shows.
    fn active_tool_activity_count(&self) -> usize {
        0
    }

    /// Drops paced assistant output so a cancel does not keep draining it.
    fn clear_pacer(&mut self);

    /// Optional cancel cue.
    fn play_cancel_sound(&mut self) {}

    /// Writes a transcript notice, matching `writeDomainNotice`.
    ///
    /// # Errors
    ///
    /// Returns the surface failure that prevented the notice from landing.
    fn write_domain_notice(&mut self, notice: SemanticNotice, persist: bool) -> Result<(), Self::Error>;

    /// Marks the footer dirty so the cancelled chrome redraws.
    fn request_footer(&mut self);

    /// Whether an approval prompt is on screen.
    fn approval_prompt_active(&self) -> bool;

    /// Whether a question prompt is on screen.
    fn question_prompt_active(&self) -> bool;
}

/// Cancels the in-flight stream, matching `InterruptRuntime.cancelActiveOperation`.
///
/// # Errors
///
/// Returns a surface or queue-review failure from the target.
pub fn cancel_active_operation<T: InterruptTarget>(target: &mut T) -> Result<(), T::Error> {
    if !target.stream().active {
        return Ok(());
    }
    // Pending approval keeps the stream active until resolution.
    // Avoid duplicate cancellation notices once the worker is cancelled.
    if target.is_cancel_requested() {
        return Ok(());
    }
    let tool_active = target.active_tool_activity_count() > 0;
    let queued = target.queued_prompt_count();
    trace_log!(
        target.tracer(),
        INPUT_TRACE_SCOPE,
        "cancel active operation queued={queued}"
    );
    trace_interrupt_requested(target, "input_active_stream");
    let queue_review_opened = target.request_cancel_opening_queue()?;
    target.clear_pacer();
    target.play_cancel_sound();
    if !tool_active {
        target.write_domain_notice(interrupted_turn_notice(InterruptedTerminalReason::Cancelled), true)?;
    }
    if tool_active && !queue_review_opened {
        return Ok(());
    }
    target.clear_stream();
    target.request_footer();
    Ok(())
}

/// Pauses a connectivity wait, matching `InterruptRuntime.pauseActiveRecovery`.
pub fn pause_active_recovery<T: InterruptTarget>(target: &mut T) -> bool {
    if !target.stream().active {
        return false;
    }
    if !target.is_connectivity_wait_active() {
        return false;
    }
    target.request_recovery_pause();
    trace_log!(target.tracer(), INPUT_TRACE_SCOPE, "model recovery pause requested");
    true
}

/// Records why a cancel was requested, matching `traceInterruptRequested`.
pub fn trace_interrupt_requested<T: InterruptTarget>(target: &T, source: &str) {
    let approval_active = target.approval_prompt_active();
    let question_active = target.question_prompt_active();
    let tool_status_count = target.active_tool_activity_count();
    let pending_tool_call = approval_active || tool_status_count > 0;
    let running_tool = tool_status_count > 0 && !approval_active && !question_active;
    let stream = target.stream();
    let active_streamed_text_response = stream.active && !pending_tool_call && !question_active;
    let last_activity = match stream.last_activity_kind {
        Some(kind) => activity_kind_name(kind),
        None => "none",
    };
    trace_event!(
        target.tracer(),
        INTERRUPT_TRACE_SCOPE,
        "cancel_requested",
        TraceContext::new(),
        "source={source} stream_active={} active_streamed_text_response={} pending_tool_call={} approval_prompt={} running_tool={} stream_activity_count={} last_activity_kind={last_activity}",
        bool_trace(stream.active),
        bool_trace(active_streamed_text_response),
        bool_trace(pending_tool_call),
        bool_trace(approval_active),
        bool_trace(running_tool),
        stream.chunks,
    );
}

const fn bool_trace(value: bool) -> &'static str {
    if value { "true" } else { "false" }
}

const fn activity_kind_name(kind: ToolActivityKind) -> &'static str {
    match kind {
        ToolActivityKind::Read => "read",
        ToolActivityKind::List => "list",
        ToolActivityKind::Write => "write",
        ToolActivityKind::Edit => "edit",
        ToolActivityKind::Open => "open",
        ToolActivityKind::Command => "command",
        ToolActivityKind::Subagent => "subagent",
        ToolActivityKind::Ask => "ask",
        ToolActivityKind::Mcp => "mcp",
    }
}

#[cfg(test)]
mod tests;
