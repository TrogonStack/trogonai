//! Reading a real process's standard input.
use async_trait::async_trait;
use trogonai_harness_host::standard_input::{StandardInput, StandardInputError};

/// Reads this process's real standard input.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeStandardInput;

impl NativeStandardInput {
    /// Standard input reached directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

#[async_trait(?Send)]
impl StandardInput for NativeStandardInput {
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        if buffer.is_empty() {
            return Ok(0);
        }
        std::io::Read::read(&mut std::io::stdin().lock(), buffer)
            .map_err(|error| StandardInputError::Failed(error.to_string()))
    }
}

#[cfg(test)]
mod tests;
