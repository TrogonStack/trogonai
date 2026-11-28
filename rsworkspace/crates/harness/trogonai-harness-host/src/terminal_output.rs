//! Writing bytes at the terminal the runtime draws on.

/// Why bytes could not be written at the terminal.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalOutputError {
    /// This host has no terminal of its own to draw on.
    #[error("this host has no terminal of its own to draw on")]
    Unsupported,
    /// The write itself failed.
    #[error("this process's own terminal could not be written to: {0}")]
    Failed(String),
}

/// A terminal frame write that stopped after accepting a prefix.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{error}")]
pub struct TerminalFrameWriteError {
    accepted_bytes: usize,
    error: TerminalOutputError,
}

impl TerminalFrameWriteError {
    /// Builds a failed frame write.
    #[must_use]
    pub const fn new(accepted_bytes: usize, error: TerminalOutputError) -> Self {
        Self { accepted_bytes, error }
    }

    /// Number of bytes accepted before the failure.
    #[must_use]
    pub const fn accepted_bytes(&self) -> usize {
        self.accepted_bytes
    }

    /// Why the write stopped.
    #[must_use]
    pub const fn error(&self) -> &TerminalOutputError {
        &self.error
    }
}

/// Writes bytes at this process's own terminal.
pub trait TerminalOutput {
    /// Writes one complete frame, reporting any prefix accepted before failure.
    ///
    /// # Errors
    ///
    /// Returns the accepted prefix length and terminal failure.
    fn write_frame(&self, bytes: &[u8]) -> Result<(), TerminalFrameWriteError>;

    /// Writes all of `bytes`, or reports that it could not.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalOutputError::Unsupported`] on a host with no
    /// terminal of its own, and [`TerminalOutputError::Failed`] when the
    /// write itself failed.
    fn write_all(&self, bytes: &[u8]) -> Result<(), TerminalOutputError> {
        self.write_frame(bytes).map_err(|failure| failure.error)
    }
}

/// A terminal-output seam for hosts with no terminal of their own.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalOutput;

impl TerminalOutput for NoTerminalOutput {
    fn write_frame(&self, _bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
        Err(TerminalFrameWriteError::new(0, TerminalOutputError::Unsupported))
    }
}

/// A terminal that keeps everything written at it.
///
/// Its own render tests compare against buffers the code under test filled directly, because
/// `writeStreamingAll` on a real `stdout` has nowhere to hand the bytes back from.
#[cfg(feature = "memory")]
#[derive(Debug, Default)]
pub struct CapturingTerminalOutput {
    written: std::cell::RefCell<Vec<u8>>,
}

#[cfg(feature = "memory")]
impl CapturingTerminalOutput {
    /// A terminal with nothing written at it yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything written at this terminal, in order.
    #[must_use]
    pub fn written(&self) -> Vec<u8> {
        self.written.borrow().clone()
    }

    /// Everything written at this terminal, as text, for a caller whose
    /// assertion reads better that way.
    ///
    /// # Errors
    ///
    /// Returns the bytes back when they are not UTF-8.
    pub fn written_text(&self) -> Result<String, Vec<u8>> {
        let written = self.written();
        String::from_utf8(written.clone()).map_err(|_| written)
    }
}

#[cfg(feature = "memory")]
impl TerminalOutput for CapturingTerminalOutput {
    fn write_frame(&self, bytes: &[u8]) -> Result<(), TerminalFrameWriteError> {
        self.written.borrow_mut().extend_from_slice(bytes);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_host_with_no_terminal_of_its_own_says_so_rather_than_dropping_the_frame() {
        assert_eq!(
            NoTerminalOutput.write_all(b"\x1b[?1049l").err(),
            Some(TerminalOutputError::Unsupported)
        );
    }

    #[cfg(feature = "memory")]
    #[test]
    fn a_capturing_terminal_keeps_every_write_in_the_order_it_arrived() {
        let terminal = CapturingTerminalOutput::new();
        terminal.write_all(b"\x1b[1;1H").expect("capturing never fails");
        terminal.write_all(b"hello").expect("capturing never fails");
        assert_eq!(
            terminal.written_text().expect("escapes and text are UTF-8"),
            "\x1b[1;1Hhello"
        );
    }
}
