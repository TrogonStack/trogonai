//! A deferred commit of a tool result, cancellable until it lands.

use std::fmt;

/// Why committing a tool result failed.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct CommitError(String);

impl CommitError {
    /// A refusal the commit callback can name without inventing a crate error.
    #[must_use]
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl From<&str> for CommitError {
    fn from(message: &str) -> Self {
        Self::new(message)
    }
}

impl From<String> for CommitError {
    fn from(message: String) -> Self {
        Self::new(message)
    }
}

/// A deferred commit of one tool result.
///
/// Calling [`Token::commit`] or [`Token::cancel`] consumes the token: the
/// reference passes the pair by value the same way, so a result is either
/// finalized or abandoned, never both.
pub struct Token {
    identity: u64,
    on_commit: Box<dyn FnOnce(u64) -> Result<(), CommitError> + Send>,
    on_cancel: Box<dyn FnOnce(u64) + Send>,
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Token")
            .field("identity", &self.identity)
            .finish_non_exhaustive()
    }
}

impl Token {
    /// Builds a token that will call `on_commit` or `on_cancel` with `identity`.
    #[must_use]
    pub fn new(
        identity: u64,
        on_commit: impl FnOnce(u64) -> Result<(), CommitError> + Send + 'static,
        on_cancel: impl FnOnce(u64) + Send + 'static,
    ) -> Self {
        Self {
            identity,
            on_commit: Box::new(on_commit),
            on_cancel: Box::new(on_cancel),
        }
    }

    /// The identity callers match when several tokens are outstanding.
    #[must_use]
    pub fn identity(&self) -> u64 {
        self.identity
    }

    /// Finalizes the result this token stands for.
    pub fn commit(self) -> Result<(), CommitError> {
        (self.on_commit)(self.identity)
    }

    /// Rolls back the side effects this token stands for.
    pub fn cancel(self) {
        (self.on_cancel)(self.identity);
    }
}

#[cfg(test)]
mod tests;
