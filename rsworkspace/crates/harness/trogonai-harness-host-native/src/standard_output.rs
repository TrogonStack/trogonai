//! Writing a real process's standard error.
//!
//! `writeAllFd`'s loop-until-everything-is-written contract carries over as [`std::io::Write::write_all`] on [`std::io::Stderr`].
use async_trait::async_trait;
use trogonai_harness_host::standard_output::{StandardOutput, StandardOutputError};

/// Writes to this process's real standard error.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeStandardOutput;

impl NativeStandardOutput {
    /// Standard error reached directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait(?Send)]
impl StandardOutput for NativeStandardOutput {
    async fn write(&mut self, bytes: &[u8]) -> Result<(), StandardOutputError> {
        std::io::Write::write_all(&mut std::io::stderr().lock(), bytes)
            .map_err(|error| StandardOutputError::Failed(error.to_string()))
    }
}

#[cfg(test)]
mod tests;
