//! What a finished tool call leaves in the session record.

use serde::{Deserialize, Serialize};

use crate::chat::ToolStatus;
use crate::id::{ToolCallId, ToolName};
use crate::memory::ToolResultMemory;
use crate::time::UnixMillis;

/// A durable tool outcome, preserving explicit permission denial provenance.
///
/// Legacy failures carry no denial provenance and remain ordinary errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedToolStatus {
    /// The tool ran and produced a result.
    Success,
    /// The tool did not, without a more specific recorded cause.
    Failure,
    /// Permission was denied before the tool could execute.
    Denied,
}

impl PersistedToolStatus {
    /// Whether the call succeeded.
    #[must_use]
    pub const fn succeeded(self) -> bool {
        matches!(self, Self::Success)
    }

    /// The name this outcome is written as.
    ///
    /// Deliberately the same spelling the serde representation uses, so a
    /// status a person reads in a session report and one a reader parses out
    /// of the same session are the same word.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Failure => "failure",
            Self::Denied => "denied",
        }
    }
}

impl From<ToolStatus> for PersistedToolStatus {
    fn from(status: ToolStatus) -> Self {
        match status {
            ToolStatus::Success => Self::Success,
            ToolStatus::Error | ToolStatus::Cancelled => Self::Failure,
            ToolStatus::Denied => Self::Denied,
        }
    }
}

/// Why a call was recorded without having run.
///
/// Naming the classification means a caller can act on which deferral it was instead of
/// matching the sentence back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolDeferral {
    /// The call was abandoned before execution.
    NotExecuted,
    /// Project instructions arrived first, so the call has to be reissued.
    ContextChanged,
}

impl ToolDeferral {
    /// The exact output text a record carries for this deferral.
    #[must_use]
    pub const fn output(self) -> &'static str {
        match self {
            Self::NotExecuted => "Not executed",
            Self::ContextChanged => concat!(
                "Scoped project instructions were added before execution. ",
                "Review them and reissue this tool call if it is still appropriate."
            ),
        }
    }

    /// The status word shown in place of a failure, where there is one.
    #[must_use]
    pub const fn status_label(self) -> Option<&'static str> {
        match self {
            Self::NotExecuted => None,
            Self::ContextChanged => Some("Reading project instructions before continuing:"),
        }
    }

    /// Recognises an output the runtime wrote itself.
    ///
    /// The match is exact: a tool that happens to print `not executed`, or the
    /// same sentence with a trailing newline, is reporting its own failure and
    /// is not a deferral.
    #[must_use]
    pub fn of_output(output: &str) -> Option<Self> {
        [Self::NotExecuted, Self::ContextChanged]
            .into_iter()
            .find(|deferral| deferral.output() == output)
    }
}

/// One finished tool call, as the session file remembers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersistedToolResult {
    /// The call this answers.
    pub call: ToolCallId,
    /// The tool that was asked to run.
    pub tool_name: ToolName,
    /// Whether it worked.
    pub status: PersistedToolStatus,
    /// The text the model was shown.
    pub output: String,
    /// The facts about that text the text no longer states.
    pub memory: ToolResultMemory,
    /// Whether the provider ran the tool rather than trogonai.
    pub provider_native: bool,
    /// Host review feedback retained for the agent, not security evidence.
    pub review_feedback: bool,
    /// When the result was recorded.
    ///
    /// Absence is absence here.
    pub created_at: Option<UnixMillis>,
    /// What the user said when asked to allow the call.
    pub permission_feedback: Vec<String>,
}

impl PersistedToolResult {
    /// A result whose output was kept whole in the transcript.
    pub fn new(call: ToolCallId, tool_name: ToolName, status: PersistedToolStatus, output: impl Into<String>) -> Self {
        let output = output.into();
        let bytes = output.len();
        Self {
            call,
            tool_name,
            status,
            output,
            memory: ToolResultMemory::inline(bytes, bytes, false),
            provider_native: false,
            review_feedback: false,
            created_at: None,
            permission_feedback: Vec::new(),
        }
    }

    /// The same result, marked as host review feedback.
    #[must_use]
    pub const fn with_review_feedback(mut self, review_feedback: bool) -> Self {
        self.review_feedback = review_feedback;
        self
    }

    /// A record for a call that never ran.
    pub fn deferred(call: ToolCallId, tool_name: ToolName, deferral: ToolDeferral) -> Self {
        Self::new(call, tool_name, PersistedToolStatus::Failure, deferral.output())
    }

    /// The same result, with what is remembered about its output.
    #[must_use]
    pub fn remembering(mut self, memory: ToolResultMemory) -> Self {
        self.memory = memory;
        self
    }

    /// The same result, recorded at an instant.
    #[must_use]
    pub const fn recorded_at(mut self, created_at: UnixMillis) -> Self {
        self.created_at = Some(created_at);
        self
    }

    /// Why the call did not run, when it did not.
    #[must_use]
    pub fn deferral(&self) -> Option<ToolDeferral> {
        match self.status {
            PersistedToolStatus::Success | PersistedToolStatus::Denied => None,
            PersistedToolStatus::Failure => ToolDeferral::of_output(&self.output),
        }
    }

    /// Whether the call was recorded without having run.
    #[must_use]
    pub fn is_deferred(&self) -> bool {
        self.deferral().is_some()
    }

    /// Whether the call was held back by new project instructions.
    #[must_use]
    pub fn is_context_deferred(&self) -> bool {
        self.deferral() == Some(ToolDeferral::ContextChanged)
    }
}

#[cfg(test)]
mod tests;
