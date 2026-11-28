//! Waiting for, and reading, the bytes a terminal sends trogonai.

use core::time::Duration;

/// How long [`TerminalInput::poll_input`] may wait for a byte.
///
/// Both of those read as accidents at a call site holding a computed number, so they are their
/// own cases here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PollTimeout {
    /// Answer with whatever has already arrived, waiting for nothing.
    Immediate,
    /// Wait at most this long.
    Until(Duration),
    /// Wait for as long as it takes.
    Forever,
}

/// What a terminal's descriptor had to say when asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct TerminalPoll {
    readable: bool,
    hung_up: bool,
    has_error: bool,
}

impl TerminalPoll {
    /// A descriptor with a byte waiting.
    #[must_use]
    pub const fn readable() -> Self {
        Self {
            readable: true,
            hung_up: false,
            has_error: false,
        }
    }

    /// A descriptor whose other end went away.
    #[must_use]
    pub const fn hung_up() -> Self {
        Self {
            readable: false,
            hung_up: true,
            has_error: false,
        }
    }

    /// A descriptor the poll reported an error on.
    #[must_use]
    pub const fn errored() -> Self {
        Self {
            readable: false,
            hung_up: false,
            has_error: true,
        }
    }

    /// A poll from the three flags `poll(2)` set, which are not exclusive:
    /// a descriptor may have a byte waiting and be hung up in the same
    /// answer.
    #[must_use]
    pub const fn new(readable: bool, hung_up: bool, has_error: bool) -> Self {
        Self {
            readable,
            hung_up,
            has_error,
        }
    }

    /// Whether there is a byte to read.
    #[must_use]
    pub const fn is_readable(self) -> bool {
        self.readable
    }

    /// Whether the terminal is gone.
    #[must_use]
    pub const fn is_closed(self) -> bool {
        self.hung_up || self.has_error
    }
}

/// Why the terminal could not be waited on or read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TerminalInputError {
    /// This host has no terminal of its own to read.
    #[error("this host has no terminal of its own to read")]
    Unsupported,
    /// The wait or the read itself failed.
    #[error("this process's own terminal could not be read: {0}")]
    Failed(String),
}

/// Waits for and reads the bytes a terminal sends this process.
pub trait TerminalInput {
    /// Whether anything has arrived, waiting no longer than `timeout`.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalInputError::Unsupported`] on a host with no
    /// terminal of its own, and [`TerminalInputError::Failed`] when the
    /// wait itself failed.
    fn poll_input(&self, timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError>;

    /// Reads whatever has arrived into `out`, up to its length.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalInputError::Unsupported`] on a host with no
    /// terminal of its own, and [`TerminalInputError::Failed`] when the
    /// read itself failed.
    fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError>;
}

/// A terminal-input seam for hosts with no terminal of their own.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoTerminalInput;

impl TerminalInput for NoTerminalInput {
    fn poll_input(&self, _timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
        Err(TerminalInputError::Unsupported)
    }

    fn read(&self, _out: &mut [u8]) -> Result<usize, TerminalInputError> {
        Err(TerminalInputError::Unsupported)
    }
}

/// A terminal that sends exactly the bytes it was built with.
///
/// That one also counts its polls and records the timeout it was handed; this records every
/// timeout it was polled with, which answers the same questions and one more.
#[cfg(feature = "memory")]
#[derive(Debug, Clone, Default)]
pub struct ScriptedTerminalInput {
    pending: std::cell::RefCell<std::collections::VecDeque<u8>>,
    timeouts: std::cell::RefCell<Vec<PollTimeout>>,
    closed_when_drained: bool,
}

#[cfg(feature = "memory")]
impl ScriptedTerminalInput {
    /// A terminal that sends `bytes` and then reports nothing further,
    /// staying open.
    #[must_use]
    pub fn new(bytes: &[u8]) -> Self {
        Self {
            pending: std::cell::RefCell::new(bytes.iter().copied().collect()),
            timeouts: std::cell::RefCell::new(Vec::new()),
            closed_when_drained: false,
        }
    }

    /// A terminal that sends `bytes` and then reports itself hung up, as a
    /// terminal whose other end closed does.
    #[must_use]
    pub fn closing(bytes: &[u8]) -> Self {
        Self {
            closed_when_drained: true,
            ..Self::new(bytes)
        }
    }

    /// Every timeout this was polled with, in order.
    #[must_use]
    pub fn polled_timeouts(&self) -> Vec<PollTimeout> {
        self.timeouts.borrow().clone()
    }
}

#[cfg(feature = "memory")]
impl TerminalInput for ScriptedTerminalInput {
    fn poll_input(&self, timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
        self.timeouts.borrow_mut().push(timeout);
        if self.pending.borrow().is_empty() {
            if self.closed_when_drained {
                Ok(TerminalPoll::hung_up())
            } else {
                Ok(TerminalPoll::default())
            }
        } else {
            Ok(TerminalPoll::readable())
        }
    }

    fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError> {
        let mut pending = self.pending.borrow_mut();
        let mut written = 0;
        while written < out.len() {
            match pending.pop_front() {
                Some(byte) => {
                    out[written] = byte;
                    written += 1;
                }
                None => break,
            }
        }
        Ok(written)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hangup_and_a_poll_error_are_both_a_terminal_with_nothing_more_coming() {
        assert!(TerminalPoll::hung_up().is_closed());
        assert!(TerminalPoll::errored().is_closed());
        assert!(!TerminalPoll::readable().is_closed());
        assert!(!TerminalPoll::default().is_closed());
        assert!(!TerminalPoll::default().is_readable());
    }

    #[test]
    fn a_terminal_may_have_a_byte_waiting_and_be_hung_up_in_the_same_answer() {
        let poll = TerminalPoll::new(true, true, false);
        assert!(poll.is_readable());
        assert!(poll.is_closed());
    }

    #[test]
    fn a_host_with_no_terminal_of_its_own_says_so_rather_than_reporting_silence() {
        assert_eq!(
            NoTerminalInput.poll_input(PollTimeout::Immediate).err(),
            Some(TerminalInputError::Unsupported)
        );
        assert_eq!(
            NoTerminalInput.read(&mut [0u8; 1]).err(),
            Some(TerminalInputError::Unsupported)
        );
    }

    #[cfg(feature = "memory")]
    #[test]
    fn a_scripted_terminal_sends_its_bytes_once_and_remembers_how_it_was_asked() {
        let terminal = ScriptedTerminalInput::new(b"ab");
        assert_eq!(
            terminal.poll_input(PollTimeout::Immediate),
            Ok(TerminalPoll::readable())
        );

        let mut out = [0u8; 4];
        assert_eq!(terminal.read(&mut out), Ok(2));
        assert_eq!(&out[..2], b"ab");

        assert_eq!(terminal.poll_input(PollTimeout::Forever), Ok(TerminalPoll::default()));
        assert_eq!(terminal.read(&mut out), Ok(0));
        assert_eq!(
            terminal.polled_timeouts(),
            vec![PollTimeout::Immediate, PollTimeout::Forever]
        );
    }

    #[cfg(feature = "memory")]
    #[test]
    fn a_terminal_that_closes_reports_itself_gone_once_its_bytes_are_read() {
        let terminal = ScriptedTerminalInput::closing(b"a");
        assert!(
            terminal
                .poll_input(PollTimeout::Immediate)
                .expect("a scripted poll always answers")
                .is_readable()
        );
        assert_eq!(terminal.read(&mut [0u8; 1]), Ok(1));
        assert!(
            terminal
                .poll_input(PollTimeout::Immediate)
                .expect("a scripted poll always answers")
                .is_closed()
        );
    }
}
