//! Toggling whether this process's own terminal echoes back what is typed
//! into it.
//!
//! `trogonai-harness-terminal` is in the wasm32 build set and a WebAssembly module has no
//! terminal to toggle, so this is a trait here with its ioctl in
//! `trogonai-harness-host-native`, the same reason [`crate::standard_output`] is.

/// Why toggling this process's own terminal echo could not be completed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalEchoError {
    /// This host has no terminal of its own to toggle echo on.
    #[error("this host cannot toggle its own terminal's echo")]
    Unsupported,
    /// The toggle itself failed.
    #[error("this process's own terminal echo could not be toggled: {0}")]
    Failed(String),
}

/// Toggles whether this process's own terminal echoes input back.
pub trait TerminalEcho {
    /// Turns echo on or off for this process's own standard output.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalEchoError::Unsupported`] on a host with no terminal
    /// of its own, and [`TerminalEchoError::Failed`] when the toggle itself
    /// failed.
    fn set_echo(&self, enabled: bool) -> Result<(), TerminalEchoError>;
}

/// A terminal-echo seam for hosts with no terminal of their own.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalEcho;

impl TerminalEcho for NoTerminalEcho {
    fn set_echo(&self, _enabled: bool) -> Result<(), TerminalEchoError> {
        Err(TerminalEchoError::Unsupported)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_terminal_of_its_own_says_so_rather_than_failing_obscurely() {
        assert_eq!(
            NoTerminalEcho.set_echo(true).err(),
            Some(TerminalEchoError::Unsupported)
        );
    }
}
