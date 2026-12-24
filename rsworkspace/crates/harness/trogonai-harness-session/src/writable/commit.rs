//! Why something a run decided did not become part of its session.

use trogonai_harness_host::private_state::DurableError;

use crate::event_log::EventLogError;

/// Why a commit did not become part of the session.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum CommitError {
    /// A proposed context checkpoint contains no summary text.
    #[error("the compaction summary contains no text; existing history was retained")]
    EmptyCompactionSummary,
    /// The event could not be written down, or does not continue the session.
    #[error(transparent)]
    Format(#[from] EventLogError),
    /// The session directory would not take a write.
    #[error("the session directory would not take the write: {0}")]
    Unavailable(#[from] DurableError),
    /// What a reader may start from could not be written beside the log.
    #[error("what a reader may start from could not be written beside the log")]
    ProjectionsUnwritable,
    /// It cannot be told whether the session's last write landed, so no turn
    /// may be written again as if the log were missing it.
    #[error("it cannot be told whether the session's last write landed")]
    Indeterminate,
}

impl CommitError {
    /// The word a trace line uses for this refusal.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::EmptyCompactionSummary => "EmptyCompactionSummary",
            Self::Format(_) => "InvalidSessionFormat",
            Self::Unavailable(error) => error.name(),
            Self::ProjectionsUnwritable => "SessionProjectionWriteFailed",
            Self::Indeterminate => "SessionCommitIndeterminate",
        }
    }
}
