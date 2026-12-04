//! The recent tool calls a session can show.

use std::num::NonZeroU64;
use std::time::{Duration, SystemTime};

use trogonai_harness_text::Capped;
use trogonai_harness_types::{ToolCallId, ToolName};

use crate::display::content_for_display;

mod constants;
pub use constants::{MAX_ARGUMENTS_BYTES, MAX_NAME_BYTES, MAX_RESULT_BYTES, TRACE_CAPACITY};

/// How a finished tool call ended, as `/trace` reports it.
///
/// The tag names are the wire labels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ToolCallOutcome {
    /// The tool finished the work it was asked for.
    Succeeded = 0,
    /// Admission or policy refused the call before it ran.
    Rejected = 1,
    /// A captured command ran and failed.
    CommandFailed = 2,
    /// The tool ran and reported failure.
    ToolFailed = 3,
    /// The runtime could not finish the call.
    RuntimeFailed = 4,
}

impl ToolCallOutcome {
    const COUNT: usize = 5;

    /// The label `/trace` prints for this outcome.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Rejected => "rejected",
            Self::CommandFailed => "command_failed",
            Self::ToolFailed => "tool_failed",
            Self::RuntimeFailed => "runtime_failed",
        }
    }

    /// Whether this outcome counts as success.
    #[must_use]
    pub const fn succeeded(self) -> bool {
        matches!(self, Self::Succeeded)
    }

    /// Collapses a boolean finish into the two outcomes journal writers still use.
    ///
    /// Call sites that only know success vs failure map failure to
    /// [`Self::ToolFailed`]. Richer outcomes are set where the failure kind is known.
    #[must_use]
    pub const fn from_ok(ok: bool) -> Self {
        if ok { Self::Succeeded } else { Self::ToolFailed }
    }
}

/// Session-wide tool-call totals that do not evict with the recent window.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ToolCallLifetimeStats {
    /// Every local tool call recorded during the session.
    pub total_calls: u64,
    outcome_counts: [u64; ToolCallOutcome::COUNT],
    /// Time spent across every recorded call.
    pub total_duration: Duration,
}

impl ToolCallLifetimeStats {
    /// Calls that finished with `outcome`.
    #[must_use]
    pub const fn count_for(self, outcome: ToolCallOutcome) -> u64 {
        self.outcome_counts[outcome as usize]
    }
}

/// Whether a tool's arguments and result stay out of the trace.
#[must_use]
pub fn withholds_payloads(tool: &ToolName) -> bool {
    tool.as_str() == "web_fetch"
}

/// What a trace kept of one call's arguments and result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TracedPayloads {
    /// Deliberately not recorded, because this tool's are sensitive.
    Withheld,
    /// Recorded, clipped to the trace's ceilings.
    Recorded {
        /// The arguments the model sent.
        arguments: Capped,
        /// The result the model was shown, with its envelope unwrapped.
        result: Capped,
    },
}

impl TracedPayloads {
    /// The arguments, when they were recorded.
    #[must_use]
    pub fn arguments(&self) -> Option<&Capped> {
        match self {
            Self::Withheld => None,
            Self::Recorded { arguments, .. } => Some(arguments),
        }
    }

    /// The result, when they were recorded.
    #[must_use]
    pub fn result(&self) -> Option<&Capped> {
        match self {
            Self::Withheld => None,
            Self::Recorded { result, .. } => Some(result),
        }
    }
}

/// One tool call, as a trace remembers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TracedToolCall {
    call_id: ToolCallId,
    name: Capped,
    started_at: SystemTime,
    duration: Duration,
    outcome: ToolCallOutcome,
    subagent: Option<NonZeroU64>,
    payloads: TracedPayloads,
}

impl TracedToolCall {
    /// Records a finished call, withholding the payloads the tool calls for.
    #[must_use]
    pub fn finished(
        call_id: ToolCallId,
        tool: &ToolName,
        started_at: SystemTime,
        duration: Duration,
        outcome: ToolCallOutcome,
        arguments: &str,
        result: &str,
    ) -> Self {
        let payloads = if withholds_payloads(tool) {
            TracedPayloads::Withheld
        } else {
            TracedPayloads::Recorded {
                arguments: Capped::new(arguments, MAX_ARGUMENTS_BYTES),
                result: Capped::new(content_for_display(result), MAX_RESULT_BYTES),
            }
        };
        Self {
            call_id,
            name: Capped::new(tool.as_str(), MAX_NAME_BYTES),
            started_at,
            duration,
            outcome,
            subagent: None,
            payloads,
        }
    }

    /// The provider identity of the call this audit record describes.
    #[must_use]
    pub const fn call_id(&self) -> &ToolCallId {
        &self.call_id
    }

    /// The same record, attributed to the subagent that made the call.
    #[must_use]
    pub const fn by(mut self, subagent: NonZeroU64) -> Self {
        self.subagent = Some(subagent);
        self
    }

    /// The tool's name, held to [`MAX_NAME_BYTES`].
    #[must_use]
    pub fn name(&self) -> &Capped {
        &self.name
    }

    /// When the call began.
    #[must_use]
    pub const fn started_at(&self) -> SystemTime {
        self.started_at
    }

    /// How long it took.
    #[must_use]
    pub const fn duration(&self) -> Duration {
        self.duration
    }

    /// How the call ended.
    #[must_use]
    pub const fn outcome(&self) -> ToolCallOutcome {
        self.outcome
    }

    /// Whether the call succeeded.
    #[must_use]
    pub const fn succeeded(&self) -> bool {
        self.outcome.succeeded()
    }

    /// The subagent that made the call, when it was not the main loop.
    #[must_use]
    pub const fn subagent(&self) -> Option<NonZeroU64> {
        self.subagent
    }

    /// What was kept of the arguments and the result.
    #[must_use]
    pub const fn payloads(&self) -> &TracedPayloads {
        &self.payloads
    }
}

/// The last [`TRACE_CAPACITY`] tool calls, oldest first.
///
/// Here it is a value a session owns: two sessions in one process then have two traces rather
/// than one interleaved one, and a test does not have to reset global state it shares with
/// every other test.
#[derive(Debug, Default)]
pub struct ToolCallTrace {
    calls: Vec<TracedToolCall>,
    lifetime: ToolCallLifetimeStats,
}

impl ToolCallTrace {
    /// An empty trace.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a call, dropping the oldest once the ring is full.
    pub fn record(&mut self, call: TracedToolCall) {
        self.lifetime.total_calls = self.lifetime.total_calls.saturating_add(1);
        self.lifetime.outcome_counts[call.outcome() as usize] =
            self.lifetime.outcome_counts[call.outcome() as usize].saturating_add(1);
        self.lifetime.total_duration = self.lifetime.total_duration.saturating_add(call.duration());
        if self.calls.len() >= TRACE_CAPACITY {
            self.calls.remove(0);
        }
        self.calls.push(call);
    }

    /// Every call held, oldest first.
    #[must_use]
    pub fn calls(&self) -> &[TracedToolCall] {
        &self.calls
    }

    /// The most recent `count` calls, oldest first.
    #[must_use]
    pub fn latest(&self, count: usize) -> &[TracedToolCall] {
        &self.calls[self.calls.len().saturating_sub(count)..]
    }

    /// How many calls are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.calls.len()
    }

    /// Whether nothing has been recorded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.calls.is_empty()
    }

    /// Session-wide totals, including calls evicted from the recent window.
    #[must_use]
    pub const fn lifetime_stats(&self) -> ToolCallLifetimeStats {
        self.lifetime
    }

    /// Forgets every call.
    pub fn clear(&mut self) {
        self.calls.clear();
        self.lifetime = ToolCallLifetimeStats::default();
    }
}

#[cfg(test)]
mod tests;
