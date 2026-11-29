//! Waiting for and reading native terminal input.
//!
//! `rustix::event::poll` bounds each wait and `rustix::io::read` obtains the bytes. Parsing remains
//! with the caller. [`PollTimeout::Forever`] maps to the poll API's absent deadline rather than a
//! negative millisecond sentinel.

use core::time::Duration;

use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput, TerminalInputError, TerminalPoll};

mod constants;
pub use constants::KEY_READ_CAPACITY;
use constants::{ESCAPE, ESCAPE_POLL};

use rustix::event::{PollFd, PollFlags, Timespec, poll};

/// Waits for and reads whatever this process's own standard input carries.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTerminalInput;

impl NativeTerminalInput {
    /// This process's own terminal, reached directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

fn timespec_from(duration: Duration) -> Timespec {
    Timespec {
        tv_sec: i64::try_from(duration.as_secs()).unwrap_or(i64::MAX) as _,
        tv_nsec: i64::from(duration.subsec_nanos()) as _,
    }
}

impl TerminalInput for NativeTerminalInput {
    fn poll_input(&self, timeout: PollTimeout) -> Result<TerminalPoll, TerminalInputError> {
        let stdin = std::io::stdin();
        let timeout = match timeout {
            PollTimeout::Immediate => Some(Timespec { tv_sec: 0, tv_nsec: 0 }),
            PollTimeout::Until(duration) => Some(timespec_from(duration)),
            PollTimeout::Forever => None,
        };
        let mut poll_fds = [PollFd::new(&stdin, PollFlags::IN)];
        match poll(&mut poll_fds, timeout.as_ref()) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => return Ok(TerminalPoll::new(false, false, false)),
            Err(error) => return Err(TerminalInputError::Failed(error.to_string())),
        }
        let revents = poll_fds[0].revents();
        Ok(TerminalPoll::new(
            revents.contains(PollFlags::IN),
            revents.contains(PollFlags::HUP),
            revents.contains(PollFlags::ERR),
        ))
    }

    fn read(&self, out: &mut [u8]) -> Result<usize, TerminalInputError> {
        loop {
            match rustix::io::read(std::io::stdin(), &mut *out) {
                Err(rustix::io::Errno::INTR) => {}
                result => {
                    return result.map_err(|error| TerminalInputError::Failed(error.to_string()));
                }
            }
        }
    }
}

/// One read from the keyboard, including a partial escape sequence.
///
/// Parsing what the bytes mean stays with the caller.
pub fn read_key_sequence(input: &impl TerminalInput) -> Result<KeyRead, TerminalInputError> {
    let mut bytes = [0_u8; KEY_READ_CAPACITY];
    let first = input.read(&mut bytes[..1])?;
    if first == 0 {
        return Ok(KeyRead { bytes, len: 0 });
    }

    let mut len = first;
    if bytes[0] == ESCAPE {
        while len < bytes.len() {
            if escape_sequence_complete(&bytes[..len]) {
                break;
            }
            let poll = input.poll_input(PollTimeout::Until(ESCAPE_POLL))?;
            if !poll.is_readable() {
                break;
            }
            let read = input.read(&mut bytes[len..=len])?;
            if read == 0 {
                break;
            }
            len += read;
        }
    }
    Ok(KeyRead { bytes, len })
}

/// Bytes returned by [`read_key_sequence`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyRead {
    bytes: [u8; KEY_READ_CAPACITY],
    len: usize,
}

impl KeyRead {
    /// The bytes that were read.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
}

/// Whether a read holds a whole escape sequence.
#[must_use]
fn escape_sequence_complete(bytes: &[u8]) -> bool {
    if bytes.len() < 3 || bytes[0] != ESCAPE {
        return false;
    }
    if !matches!(bytes[1], b'[' | b'O') {
        return true;
    }
    let Some(&final_byte) = bytes.last() else {
        return false;
    };
    final_byte.is_ascii_uppercase() || final_byte == b'~'
}

#[cfg(test)]
mod tests;
