//! Toggling echo on a real process's own standard output.

use trogonai_harness_host::terminal_echo::{TerminalEcho, TerminalEchoError};

/// Toggles echo on this process's own standard output.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTerminalEcho;

impl NativeTerminalEcho {
    /// This process's own terminal echo, reached directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl TerminalEcho for NativeTerminalEcho {
    fn set_echo(&self, enabled: bool) -> Result<(), TerminalEchoError> {
        crate::pty::set_echo(std::io::stdout(), enabled).map_err(|error| TerminalEchoError::Failed(error.to_string()))
    }
}

#[cfg(test)]
mod tests;
