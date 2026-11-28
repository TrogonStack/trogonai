//! Asking this process's own terminal how many rows and columns it has.
//!
//! A terminal that reports zero rows or zero columns is not a size the
//! reference will use: `queryLayout` fails on `ws.row == 0 or ws.col == 0`
//! exactly as it fails on the ioctl itself. [`trogonai_harness_types::WindowSize`] cannot
//! hold a zero, so that check is the constructor here rather than a branch
//! every caller repeats.

use trogonai_harness_types::WindowSize;

/// Which of this process's own streams to measure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TerminalStream {
    /// This process's own standard input, as `TerminalState.queryLayout`
    /// measures through its `stdin_fd`.
    StandardInput,
    /// This process's standard output stream.
    StandardOutput,
}

/// Why this process's own terminal size could not be read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalWindowError {
    /// This host has no terminal of its own to measure.
    #[error("this host has no terminal of its own to measure")]
    Unsupported,
    /// The terminal refused the request, or answered with no rows or no columns.
    #[error("this process's own terminal size could not be read")]
    UnableToReadTerminalSize,
}

/// Reads how large this process's own terminal is.
pub trait TerminalWindow {
    /// The current size of `stream`.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalWindowError::Unsupported`] on a host with no
    /// terminal of its own, and
    /// [`TerminalWindowError::UnableToReadTerminalSize`] when the terminal
    /// refused the request or answered with no rows or no columns.
    fn size(&self, stream: TerminalStream) -> Result<WindowSize, TerminalWindowError>;
}

/// A terminal-size seam for hosts with no terminal of their own.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalWindow;

impl TerminalWindow for NoTerminalWindow {
    fn size(&self, _stream: TerminalStream) -> Result<WindowSize, TerminalWindowError> {
        Err(TerminalWindowError::Unsupported)
    }
}

/// A terminal that is always the size it was built with, on either stream.
#[cfg(feature = "memory")]
#[derive(Debug, Clone, Copy)]
pub struct FixedTerminalWindow(WindowSize);

#[cfg(feature = "memory")]
impl FixedTerminalWindow {
    /// A terminal of exactly this size.
    #[must_use]
    pub const fn new(size: WindowSize) -> Self {
        Self(size)
    }
}

#[cfg(feature = "memory")]
impl TerminalWindow for FixedTerminalWindow {
    fn size(&self, _stream: TerminalStream) -> Result<WindowSize, TerminalWindowError> {
        Ok(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_terminal_of_its_own_says_so_rather_than_guessing_a_size() {
        assert_eq!(
            NoTerminalWindow.size(TerminalStream::StandardOutput).err(),
            Some(TerminalWindowError::Unsupported)
        );
    }

    #[cfg(feature = "memory")]
    #[test]
    fn a_terminal_built_at_a_size_reports_that_size_on_either_stream() {
        let size = WindowSize::new(24, 80).expect("24 by 80 is a size");
        let window = FixedTerminalWindow::new(size);
        assert_eq!(window.size(TerminalStream::StandardInput), Ok(size));
        assert_eq!(window.size(TerminalStream::StandardOutput), Ok(size));
    }
}
