//! Writing bytes at a real terminal.
//!
//! [`std::io::Write::write_all`] on a locked [`std::io::Stdout`] is `writeStreamingAll`: it loops over short writes rather than reporting one, and holding the lock for the whole sequence is what keeps a frame from being interleaved with anything else this process writes.

use std::io::Write;

use trogonai_harness_host::terminal_output::{TerminalFrameWriteError, TerminalOutput, TerminalOutputError};

/// Writes at this process's own standard output.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTerminalOutput;

impl NativeTerminalOutput {
    /// This process's own terminal, reached directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

/// Writes text to this process's standard output.
pub fn write_stdout(text: &str) -> Result<(), trogonai_harness_host::terminal_output::TerminalOutputError> {
    NativeTerminalOutput::new().write_all(text.as_bytes())
}

/// Writes formatted text to this process's standard output.
pub fn write_stdout_fmt(
    arguments: std::fmt::Arguments<'_>,
) -> Result<(), trogonai_harness_host::terminal_output::TerminalOutputError> {
    write_stdout(&format!("{arguments}"))
}

impl TerminalOutput for NativeTerminalOutput {
    fn write_frame(&self, bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
        let stdout = std::io::stdout();
        let mut stdout = stdout.lock();
        let mut accepted_bytes = 0;
        while accepted_bytes < bytes.len() {
            match stdout.write(&bytes[accepted_bytes..]) {
                Ok(0) => {
                    return Err(TerminalFrameWriteError::new(
                        accepted_bytes,
                        TerminalOutputError::Failed("terminal write made no progress".to_owned()),
                    ));
                }
                Ok(written) => accepted_bytes += written,
                Err(error) => {
                    return Err(TerminalFrameWriteError::new(
                        accepted_bytes,
                        TerminalOutputError::Failed(error.to_string()),
                    ));
                }
            }
        }
        stdout.flush().map_err(|error| {
            TerminalFrameWriteError::new(accepted_bytes, TerminalOutputError::Failed(error.to_string()))
        })
    }
}

#[cfg(test)]
mod tests;
