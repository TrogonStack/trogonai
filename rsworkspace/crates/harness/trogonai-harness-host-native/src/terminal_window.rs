//! Reading a real terminal's size.

use trogonai_harness_host::terminal_window::{TerminalStream, TerminalWindow, TerminalWindowError};
use trogonai_harness_types::WindowSize;

/// Reads the size of the terminal this process was given.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTerminalWindow;

impl NativeTerminalWindow {
    /// This process's own terminal, reached directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl TerminalWindow for NativeTerminalWindow {
    fn size(&self, stream: TerminalStream) -> Result<WindowSize, TerminalWindowError> {
        let size = match stream {
            TerminalStream::StandardInput => rustix::termios::tcgetwinsize(std::io::stdin()),
            TerminalStream::StandardOutput => rustix::termios::tcgetwinsize(std::io::stdout()),
        }
        .map_err(|_| TerminalWindowError::UnableToReadTerminalSize)?;
        WindowSize::new(size.ws_row, size.ws_col).ok_or(TerminalWindowError::UnableToReadTerminalSize)
    }
}

#[cfg(test)]
mod tests;
