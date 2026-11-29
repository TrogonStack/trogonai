//! Where a command's output goes once there is more of it than may be held.

use std::fmt::Debug;

use async_trait::async_trait;

use crate::command_output::Stream;

/// Why a command's output could not be kept.
#[derive(Debug, thiserror::Error)]
pub enum ArtifactError {
    /// There was nowhere to write the output.
    #[error("the command output has nowhere to go: {0}")]
    Unavailable(String),
    /// The output could not be written, made durable, or named.
    #[error("the command output could not be kept: {0}")]
    Failed(String),
}

/// The three files one command's spilled output was written to.
///
/// Standard output and standard error are kept apart as well as together,
/// because a command that failed is usually read by its complaint alone and a
/// command that succeeded is usually read by its output alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArtifactFiles {
    /// Where both streams were written, interleaved as they arrived.
    pub output_file: String,
    /// Where standard output alone was written.
    pub stdout_file: String,
    /// Where standard error alone was written.
    pub stderr_file: String,
}

/// Somewhere a run may put output it cannot hand over.
///
/// A run asks for an artifact only once it has already written past what it may
/// keep, so creating one is the expensive thing that most runs never do.
#[async_trait]
pub trait CommandArtifacts: Debug + Send + Sync {
    /// Opens somewhere for one command's output to be written.
    ///
    /// The artifact borrows from what opened it, because what opens one is a
    /// filesystem or a session's store and neither of those is something a
    /// single command's output should own a copy of.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactError`] when there is nowhere to write, or when what
    /// was opened could not be prepared.
    async fn create(&self) -> Result<Box<dyn CommandArtifact + '_>, ArtifactError>;
}

/// One command's output, being written somewhere as it arrives.
#[async_trait]
pub trait CommandArtifact: Debug + Send {
    /// Writes `bytes` from `stream` to the combined file and to that stream's.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactError`] when the bytes could not be written.
    async fn append(&mut self, stream: Stream, bytes: &[u8]) -> Result<(), ArtifactError>;

    /// Makes what was written durable, names it for good, and closes it.
    ///
    /// Settling consumes the artifact because the names it answers with are the
    /// names it has after settling: a store that addresses its files by the
    /// digest of their contents cannot know them until nothing more is coming.
    ///
    /// # Errors
    ///
    /// Returns [`ArtifactError`] when the output could not be made durable or
    /// could not be given its settled name.
    async fn settle(self: Box<Self>) -> Result<ArtifactFiles, ArtifactError>;
}
