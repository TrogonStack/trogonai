//! What one MCP tool call came back as.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

use trogonai_harness_types::ToolImage;

use crate::elicitation::{Operation, Wire};

/// How a tool call ended.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CallStatus {
    /// The tool ran and answered.
    #[default]
    Success,
    /// The tool ran and reported a failure of its own.
    ToolFailure,
    /// The server refused, or answered something this client cannot read.
    ProtocolFailure,
    /// The server wants answers before it will run.
    InputRequired,
}

/// Where a legacy URL-required interaction has got to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LegacyUrlPhase {
    /// Waiting for the person to agree to open the URL.
    #[default]
    Consent,
    /// The URL was opened; waiting for the server to say it finished.
    AwaitCompletion,
}

/// Whether one legacy URL interaction has finished, and how.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LegacyUrlCompletionStatus {
    /// Still open.
    #[default]
    Pending = 0,
    /// The server said it finished.
    Completed = 1,
    /// It was abandoned before the server said anything.
    Cancelled = 2,
}

impl LegacyUrlCompletionStatus {
    const fn from_bits(bits: u8) -> Self {
        match bits {
            1 => Self::Completed,
            2 => Self::Cancelled,
            _ => Self::Pending,
        }
    }
}

/// Shared wake state for one legacy URL-required interaction.
///
/// Rust cannot state that rule, and a lifetime that could would spread through every call
/// result, so the state is shared instead: an adapter that keeps its handle keeps a live object
/// rather than a dangling one.
#[derive(Debug, Default)]
pub struct LegacyUrlCompletionSignal {
    wake: AtomicBool,
    status: AtomicU8,
}

impl LegacyUrlCompletionSignal {
    /// A signal nobody has finished yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether whoever is waiting on this should look again.
    #[must_use]
    pub fn is_awake(&self) -> bool {
        self.wake.load(Ordering::Acquire)
    }

    /// Tells whoever is waiting to look again.
    ///
    /// Publish the status before waking, never after: the waiter reads the
    /// status the moment it wakes.
    pub fn wake(&self) {
        self.wake.store(true, Ordering::Release);
    }

    /// The flag whoever is waiting watches.
    ///
    /// The question a person is looking at is interrupted by the server
    /// confirming just as it is by the person answering, so the waiting side
    /// takes this as its cancel flag.
    #[must_use]
    pub const fn wake_flag(&self) -> &AtomicBool {
        &self.wake
    }

    /// What this interaction has settled as.
    #[must_use]
    pub fn status(&self) -> LegacyUrlCompletionStatus {
        LegacyUrlCompletionStatus::from_bits(self.status.load(Ordering::Acquire))
    }

    /// Records how this interaction settled.
    pub fn set_status(&self, status: LegacyUrlCompletionStatus) {
        self.status.store(status as u8, Ordering::Release);
    }
}

/// Everything the caller needs in order to answer and try again.
#[derive(Clone, Debug, Default)]
pub struct InputRequired {
    /// The questions, rendered as the object an answer is keyed against.
    pub input_requests_json: String,
    /// The server's opaque state, carried back untouched.
    pub request_state_json: Option<String>,
    /// Whether the retry must go out without an answer payload.
    ///
    /// The `2025-11-25` legacy wire asks a URL question through an error rather
    /// than a result, and expects the same call again once the person is done,
    /// not a call carrying what they said.
    pub legacy_retry_without_responses: bool,
    /// Where a legacy URL interaction has got to.
    pub legacy_url_phase: LegacyUrlPhase,
    /// Wake state for a legacy URL interaction, when one is open.
    pub legacy_url_completion_signal: Option<Arc<LegacyUrlCompletionSignal>>,
}

/// Where one question came from, and what would make it stale.
///
/// The generations are separate counters because they move independently: a
/// reconnect, a re-authentication and a catalog refresh each invalidate a
/// pending question for a different reason.
#[derive(Clone, Copy, Debug)]
pub struct InputOrigin<'origin> {
    /// The wire the question was asked over.
    pub wire: Wire,
    /// The server that asked.
    pub server_name: &'origin str,
    /// The call it was raised from the middle of.
    pub operation: Operation<'origin>,
    /// The runtime that owned the connection.
    pub runtime_generation: u64,
    /// The connection it was asked over.
    pub connection_generation: u64,
    /// The client that asked.
    pub client_generation: u64,
    /// The catalog it was asked against.
    pub catalog_generation: u64,
    /// The request within the connection.
    pub request_generation: u64,
    /// The credentials in force when it was asked.
    pub auth_generation: u64,
    /// When the question stops being answerable.
    pub deadline_ms: i64,
    /// Set when the whole operation is being abandoned.
    pub lifecycle_cancel_flag: Option<&'origin AtomicBool>,
}

/// One legacy URL interaction the server says has finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct LegacyUrlCompletion<'completion> {
    /// The server it belongs to.
    pub server_name: &'completion str,
    /// Which elicitation finished.
    pub elicitation_id: &'completion str,
    /// The runtime that asked.
    pub runtime_generation: u64,
    /// The connection it was asked over.
    pub connection_generation: u64,
    /// The client that asked.
    pub client_generation: u64,
    /// The credentials in force when it was asked.
    pub auth_generation: u64,
}

/// What consuming a finished legacy URL interaction left behind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LegacyUrlConsumeTransition {
    /// Nobody was waiting on that one.
    Missing,
    /// It was consumed, along with whatever it had left to publish.
    Consumed(Option<String>),
}

/// Whether a legacy URL interaction is still open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LegacyUrlAcceptStatus {
    /// Opened; the server has not said it finished.
    AwaitingCompletion,
    /// Finished.
    Completed,
}

/// What accepting a legacy URL interaction turned out to be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LegacyUrlAcceptTransition {
    /// Nobody was waiting on that one.
    Missing,
    /// Recorded; the server has not said it finished.
    AwaitingCompletion,
    /// It had already finished, with this to publish.
    Completed(String),
}

/// Where legacy URL interactions are tracked.
pub trait LegacyUrlCompletionSink {
    /// Records that a URL interaction was opened.
    ///
    /// Keyed by the outbound ACP elicitation id, which is unique, and not by the
    /// legacy wire id, which repeats across recovered connections and so cannot
    /// own the cleanup.
    fn accept(&self, origin: &InputOrigin<'_>, elicitation_id: &str) -> LegacyUrlAcceptTransition;

    /// Records that the server said one finished.
    fn consume(&self, completion: &LegacyUrlCompletion<'_>) -> LegacyUrlConsumeTransition;

    /// Hands off a payload that is now the sink's to deliver.
    fn publish(&self, payload: String);
}

/// One finished `tools/call`.
#[derive(Clone, Debug, Default)]
pub struct CallResult {
    /// The text the model receives, already masked and clamped.
    pub model_output: String,
    /// Complete sanitized text to retain only when a caller can actually store it.
    pub durable_text: Option<trogonai_harness_types::DurableToolText>,
    /// Images delivered beside the text.
    pub images: Vec<ToolImage>,
    /// How the call ended.
    pub status: CallStatus,
    /// What the server is waiting on, when it is waiting on something.
    pub input_required: Option<InputRequired>,
}

impl CallResult {
    /// Unwraps into the text the model receives, dropping the rest.
    #[must_use]
    pub fn into_model_output(self) -> String {
        self.model_output
    }
}

#[cfg(test)]
mod tests;
