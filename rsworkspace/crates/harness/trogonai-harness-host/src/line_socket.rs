//! Telling something else on this machine one line at a time.
//!
//! A terminal multiplexer the runtime reports its state to listens on a socket and
//! answers each line with one of its own. The connection, the write and the
//! bounded wait for that answer are all here rather than above, because the
//! alternative is a byte-stream seam nothing else in the workspace would use,
//! and because a host with no sockets to reach can then say so in one place.
//!
//! Waiting for the answer is the point rather than an afterthought. The peer
//! applies each line as it reads it, so waiting is what keeps two reports sent
//! in quick succession from arriving in the other order.

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;

/// Why one line could not be delivered.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum LineSocketError {
    /// This host has no sockets to reach.
    #[error("this host cannot reach a local socket")]
    Unsupported,
    /// Nothing was listening at that path.
    #[error("nothing is listening at {0}")]
    NotConnected(String),
    /// The socket failed while the line was being written or answered.
    #[error("the socket failed: {0}")]
    Failed(String),
}

/// A socket on this machine that takes one line and answers with one.
#[async_trait]
pub trait LineSocket: Send + Sync {
    /// Writes `line` to whatever is listening at `path`, then waits.
    ///
    /// The answer is waited for and discarded: what it says does not matter,
    /// and that it arrived is what puts this line in front of the next one. A
    /// peer that says nothing within `reply_budget` costs that long and no
    /// more, and is not a failure.
    ///
    /// # Errors
    ///
    /// [`LineSocketError::Unsupported`] on a host with no sockets,
    /// [`LineSocketError::NotConnected`] when nothing is listening, and
    /// [`LineSocketError::Failed`] when the socket broke mid-exchange.
    async fn exchange(&self, path: &Path, line: &str, reply_budget: Duration) -> Result<(), LineSocketError>;
}

mod constants;
pub use constants::MAX_LINE_BYTES;

/// Whether `line` is one non-empty line of printable text within
/// [`MAX_LINE_BYTES`].
///
/// A newline inside the line would let one call smuggle a second request past
/// the host, so a host refuses it rather than splitting it.
#[must_use]
pub fn admissible_line(line: &str) -> bool {
    !line.is_empty() && line.len() <= MAX_LINE_BYTES && !line.chars().any(char::is_control)
}

/// A socket seam for hosts with nothing to reach.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoLineSocket;

#[async_trait]
impl LineSocket for NoLineSocket {
    async fn exchange(&self, _path: &Path, _line: &str, _reply_budget: Duration) -> Result<(), LineSocketError> {
        Err(LineSocketError::Unsupported)
    }
}

#[cfg(test)]
mod tests;
