//! Writing to whatever this process's own standard error carries.

use async_trait::async_trait;

/// Why a write to standard error could not be completed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StandardOutputError {
    /// This host has no standard error to write to.
    #[error("this host cannot write standard error")]
    Unsupported,
    /// The write itself failed.
    #[error("standard error could not be written: {0}")]
    Failed(String),
}

/// This process's own standard error, written as a control-reporting relay
/// rather than a line-oriented console.
#[async_trait(?Send)]
pub trait StandardOutput {
    /// Writes all of `bytes`, waiting until every byte is accepted.
    ///
    /// # Errors
    ///
    /// Returns [`StandardOutputError::Unsupported`] on a host with no
    /// standard error, and [`StandardOutputError::Failed`] when the write
    /// itself failed.
    async fn write(&mut self, bytes: &[u8]) -> Result<(), StandardOutputError>;
}

/// A standard-error seam for hosts with none to write to.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStandardOutput;

#[async_trait(?Send)]
impl StandardOutput for NoStandardOutput {
    async fn write(&mut self, _bytes: &[u8]) -> Result<(), StandardOutputError> {
        Err(StandardOutputError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_standard_error_says_so_rather_than_failing_obscurely() {
        let written = futures_executor::block_on(NoStandardOutput.write(b"native pty control frame"));
        assert_eq!(written.err(), Some(StandardOutputError::Unsupported));
    }
}
