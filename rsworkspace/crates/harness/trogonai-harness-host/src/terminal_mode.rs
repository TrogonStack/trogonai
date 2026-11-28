//! Putting this process's own terminal into the one-keystroke-at-a-time,
//! unechoed mode an interactive screen reads under, and putting it back.
//!
//! The two `tcsetattr` actions differ on purpose and are kept: the
//! reference enters raw mode with `.NOW` and leaves it with `.FLUSH`,
//! discarding whatever was typed while a screen it is tearing down still
//! owned the terminal.

use crate::terminal_probe::{TerminalBackground, TerminalPosition, TerminalProbe, TerminalProbeError};

/// Why this process's own terminal mode could not be changed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalModeError {
    /// This host has no terminal of its own to switch modes on.
    #[error("this host has no terminal of its own to switch modes on")]
    Unsupported,
    /// Standard input or standard output is not a terminal.
    #[error("standard input and standard output are not both a terminal")]
    NotATerminal,
    /// Reading or applying the terminal attributes failed.
    #[error("this process's own terminal attributes could not be changed: {0}")]
    Failed(String),
}

/// Switches this process's own terminal in and out of raw mode.
///
/// The probe capability is paired with mode control because querying a shell
/// terminal is only safe while that same terminal is in raw mode.
pub trait TerminalMode: TerminalProbe {
    /// Whether this process is attached to a terminal it can drive.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalModeError::Unsupported`] on a host with no
    /// terminal of its own, and [`TerminalModeError::NotATerminal`] when
    /// either stream is not a terminal.
    fn ensure_interactive(&self) -> Result<(), TerminalModeError>;

    /// Captures the current attributes of this process's own standard input
    /// and switches it to raw mode.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalModeError::Unsupported`] on a host with no
    /// terminal of its own, and [`TerminalModeError::Failed`] when the
    /// attributes could not be read or applied.
    fn enter_raw(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError>;

    /// Captures the current attributes and switches to raw mode after
    /// discarding input that was queued under the previous mode.
    ///
    /// The inline team picker uses this form so a newline left by the command
    /// invocation cannot immediately choose a team.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalModeError::Unsupported`] on a host with no terminal
    /// of its own, and [`TerminalModeError::Failed`] when the attributes could
    /// not be read or applied.
    fn enter_raw_flushing(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError>;
}

/// A terminal held in raw mode, restorable to the attributes it had before.
pub trait RawTerminalMode: Send {
    /// Whether raw mode is currently applied.
    fn is_raw(&self) -> bool;

    /// Restores the attributes captured when raw mode was entered,
    /// discarding anything typed since.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalModeError::Failed`] when the attributes could not
    /// be applied.
    fn restore(&mut self) -> Result<(), TerminalModeError>;

    /// Applies raw mode again, over the same captured attributes.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalModeError::Failed`] when the attributes could not
    /// be applied.
    fn reapply(&mut self) -> Result<(), TerminalModeError>;
}

/// A terminal-mode seam for hosts with no terminal of their own.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalMode;

impl TerminalProbe for NoTerminalMode {
    fn stdin_is_interactive(&self) -> bool {
        false
    }

    fn query_cursor_position(&self) -> Result<TerminalPosition, TerminalProbeError> {
        Err(TerminalProbeError::Unsupported)
    }

    fn query_background(&self) -> Result<TerminalBackground, TerminalProbeError> {
        Err(TerminalProbeError::Unsupported)
    }
}

impl TerminalMode for NoTerminalMode {
    fn ensure_interactive(&self) -> Result<(), TerminalModeError> {
        Err(TerminalModeError::Unsupported)
    }

    fn enter_raw(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        Err(TerminalModeError::Unsupported)
    }

    fn enter_raw_flushing(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        Err(TerminalModeError::Unsupported)
    }
}

/// A terminal that switches modes by remembering that it did.
#[cfg(feature = "memory")]
#[derive(Debug, Clone, Copy, Default)]
pub struct AlwaysRawTerminalMode;

#[cfg(feature = "memory")]
impl TerminalProbe for AlwaysRawTerminalMode {
    fn stdin_is_interactive(&self) -> bool {
        true
    }

    fn query_cursor_position(&self) -> Result<TerminalPosition, TerminalProbeError> {
        TerminalPosition::new(1, 1).ok_or(TerminalProbeError::InvalidResponse)
    }

    fn query_background(&self) -> Result<TerminalBackground, TerminalProbeError> {
        Err(TerminalProbeError::Unsupported)
    }
}

#[cfg(feature = "memory")]
impl TerminalMode for AlwaysRawTerminalMode {
    fn ensure_interactive(&self) -> Result<(), TerminalModeError> {
        Ok(())
    }

    fn enter_raw(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        Ok(Box::new(RememberedRawTerminalMode { raw: true }))
    }

    fn enter_raw_flushing(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        Ok(Box::new(RememberedRawTerminalMode { raw: true }))
    }
}

#[cfg(feature = "memory")]
#[derive(Debug, Clone, Copy)]
struct RememberedRawTerminalMode {
    raw: bool,
}

#[cfg(feature = "memory")]
impl RawTerminalMode for RememberedRawTerminalMode {
    fn is_raw(&self) -> bool {
        self.raw
    }

    fn restore(&mut self) -> Result<(), TerminalModeError> {
        self.raw = false;
        Ok(())
    }

    fn reapply(&mut self) -> Result<(), TerminalModeError> {
        self.raw = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_terminal_of_its_own_says_so_rather_than_pretending_to_be_interactive() {
        assert_eq!(
            NoTerminalMode.ensure_interactive().err(),
            Some(TerminalModeError::Unsupported)
        );
        assert!(matches!(
            NoTerminalMode.enter_raw().err(),
            Some(TerminalModeError::Unsupported)
        ));
    }

    #[cfg(feature = "memory")]
    #[test]
    fn a_terminal_that_is_already_raw_still_reports_leaving_and_retaking_it() {
        let mut raw = AlwaysRawTerminalMode
            .enter_raw()
            .expect("an always-raw terminal enters raw mode");
        assert!(raw.is_raw());
        raw.restore().expect("leaving raw mode always succeeds here");
        assert!(!raw.is_raw());
        raw.reapply().expect("retaking raw mode always succeeds here");
        assert!(raw.is_raw());
    }
}
