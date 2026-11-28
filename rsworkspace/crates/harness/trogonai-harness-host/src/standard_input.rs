//! Reading whatever this process's own standard input carries.
//!
//! `trogonai-harness-terminal` is in the wasm32 build set and a WebAssembly module has no
//! standard input to read, so this is a trait with its syscall in
//! `trogonai-harness-host-native`, the same reason [`crate::foreground_child`] is.

use async_trait::async_trait;

/// Why a read from standard input could not be completed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum StandardInputError {
    /// This host has no standard input to read.
    #[error("this host cannot read standard input")]
    Unsupported,
    /// The read itself failed.
    #[error("standard input could not be read: {0}")]
    Failed(String),
}

/// This process's own standard input, read as a byte relay rather than a
/// line-oriented console.
#[async_trait(?Send)]
pub trait StandardInput {
    /// Reads whatever is available into `buffer`, waiting for at least one
    /// byte unless the stream has ended.
    ///
    /// `Ok(0)` is end of stream, matching [`std::io::Read::read`]: the peer
    /// that fed this process its input closed its end, and `runCapture`'s own
    /// loop takes that as its ordinary way to stop, not a failure.
    ///
    /// # Errors
    ///
    /// Returns [`StandardInputError::Unsupported`] on a host with no standard
    /// input, and [`StandardInputError::Failed`] when the read itself failed.
    async fn read(&mut self, buffer: &mut [u8]) -> Result<usize, StandardInputError>;
}

/// A standard-input seam for hosts with none to read.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoStandardInput;

#[async_trait(?Send)]
impl StandardInput for NoStandardInput {
    async fn read(&mut self, _buffer: &mut [u8]) -> Result<usize, StandardInputError> {
        Err(StandardInputError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_standard_input_says_so_rather_than_failing_obscurely() {
        let mut buffer = [0u8; 8];
        let read = futures_executor::block_on(NoStandardInput.read(&mut buffer));
        assert_eq!(read.err(), Some(StandardInputError::Unsupported));
    }
}
