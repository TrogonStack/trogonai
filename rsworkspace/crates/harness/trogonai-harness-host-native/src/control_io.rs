//! The pty-side half of the native control protocol: the fixed 5-byte
//! control-frame decode, and the pty-master poll/timeout output read.
//!
//! Both read raw bytes off a descriptor; the side that interprets a decoded frame or an output chunk against a live session lives above this crate, since nothing above `trogonai-harness-host` may depend on `trogonai-harness-host-native` (see this crate's own `lib.rs` doc). So this module knows the wire shape of a control frame and nothing about what a `shell_ready` or `command_started` kind byte means: that typed vocabulary is `trogonai-harness-terminal`'s `native_session::control::ControlKind`, one layer up, and is not reachable from here.
//!
//! No consumer wires either function in yet. [`crate::terminal_session`]'s
//! `NativeTerminalSessions` spawns directly rather than through the two-hop
//! launcher `readControlFile`/`readOutputChunk` were built for (see that
//! module's own doc, and [`crate::pty`]'s `spawn_piped`). These are `pub
//! fn`s ahead of that consumer, not dead code: a `pub` item in a library
//! crate is not flagged unused the way a private one is.

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fd::AsFd;
use rustix::io::{self, Errno};

use crate::pty::{ReadExactError, read_exact_fd};

mod constants;
pub use constants::CONTROL_FRAME_LEN;

/// A decoded control frame: a one-byte kind (`1..=7` on the wire) and a
/// little-endian `u32` value whose meaning depends on the kind.
///
/// This crate does not know what a kind byte means, only that it decoded to
/// one of the seven the wire format defines; `trogonai-harness-terminal`'s own
/// `ControlKind` is the typed version of the same byte, one layer up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlFrame {
    /// The raw kind byte, already checked to be `1..=7`.
    pub kind: u8,
    /// The little-endian `u32` that followed the kind byte.
    pub value: u32,
}

/// `bytes[0]` was not one of the seven control-frame kinds the wire format
/// defines.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("control frame kind {0} is not one of the seven the wire format defines")]
pub struct InvalidControlFrameError(pub u8);
/// Former name of [`InvalidControlFrameError`].
pub type InvalidControlFrame = InvalidControlFrameError;

/// Decodes a control frame from exactly [`CONTROL_FRAME_LEN`] bytes already
/// read off the wire.
///
/// # Errors
///
/// Returns [`InvalidControlFrameError`] when `bytes[0]` is not `1..=7`.
pub fn decode_control_frame(bytes: [u8; CONTROL_FRAME_LEN]) -> Result<ControlFrame, InvalidControlFrameError> {
    if !(1..=7).contains(&bytes[0]) {
        return Err(InvalidControlFrameError(bytes[0]));
    }
    let mut value_bytes = [0u8; 4];
    value_bytes.copy_from_slice(&bytes[1..5]);
    Ok(ControlFrame {
        kind: bytes[0],
        value: u32::from_le_bytes(value_bytes),
    })
}

/// Why [`read_control_frame`] could not produce a frame.
#[derive(Debug, thiserror::Error)]
pub enum ReadControlFrameError {
    /// The descriptor ended before a full frame could be read.
    #[error(transparent)]
    Read(#[from] ReadExactError),
    /// The bytes that were read are not a valid control frame.
    #[error(transparent)]
    Invalid(#[from] InvalidControlFrameError),
}

/// Reads and decodes one control frame off `fd`.
///
/// # Errors
///
/// Returns [`ReadControlFrameError::Read`] when `fd` ends before a full
/// frame is read, or [`ReadControlFrameError::Invalid`] when the frame that
/// was read is not one of the seven the wire format defines.
pub fn read_control_frame(fd: impl AsFd) -> Result<ControlFrame, ReadControlFrameError> {
    let mut bytes = [0u8; CONTROL_FRAME_LEN];
    read_exact_fd(fd, &mut bytes)?;
    Ok(decode_control_frame(bytes)?)
}

/// Why [`read_output_chunk`] could not read anything at all.
#[derive(Debug, thiserror::Error)]
pub enum ReadOutputChunkError {
    /// The descriptor had nothing left before any byte of this chunk was
    /// read.
    #[error("the descriptor ended before any output was read")]
    EndOfStream,
    /// The poll or the read itself failed before any byte of this chunk was
    /// read.
    #[error(transparent)]
    Io(#[from] Errno),
}

fn timespec_from_millis(timeout_ms: i32) -> Option<Timespec> {
    let timeout_ms = u64::try_from(timeout_ms).ok()?;
    Some(Timespec {
        tv_sec: (timeout_ms / 1000) as _,
        tv_nsec: ((timeout_ms % 1000) * 1_000_000) as _,
    })
}

/// Reads up to `buffer.len()` bytes from `fd`, polling with `timeout_ms`
/// before the first read and with a 1ms timeout after, so a chunk already
/// arriving is drained without waiting the full timeout again for more.
///
/// A hangup or an error on the descriptor is read from rather than treated as
/// the end: whatever was already buffered before the far end went away is
/// still this chunk's, and the end only comes once a read confirms there is
/// nothing behind it.
///
/// # Errors
///
/// Returns [`ReadOutputChunkError::EndOfStream`] when `fd` has nothing left
/// before any byte of this call's chunk was read, or
/// [`ReadOutputChunkError::Io`] when the poll or the read itself fails
/// before any byte was read.
pub fn read_output_chunk(fd: impl AsFd, buffer: &mut [u8], timeout_ms: i32) -> Result<usize, ReadOutputChunkError> {
    let fd = fd.as_fd();
    let mut total = 0;
    let mut poll_timeout_ms = timeout_ms;
    while total < buffer.len() {
        let timeout = timespec_from_millis(poll_timeout_ms);
        let mut poll_fds = [PollFd::new(&fd, PollFlags::IN)];
        poll(&mut poll_fds, timeout.as_ref())?;
        let revents = poll_fds[0].revents();
        if revents.is_empty() {
            break;
        }
        if !revents.intersects(PollFlags::IN | PollFlags::HUP | PollFlags::ERR) {
            if total == 0 {
                return Err(ReadOutputChunkError::EndOfStream);
            }
            break;
        }
        let count = match io::read(fd, &mut buffer[total..]) {
            Ok(count) => count,
            Err(Errno::INTR) => continue,
            Err(Errno::WOULDBLOCK) => {
                if total == 0 && revents.intersects(PollFlags::HUP | PollFlags::ERR) {
                    return Err(ReadOutputChunkError::EndOfStream);
                }
                break;
            }
            Err(errno) => {
                if total != 0 {
                    break;
                }
                return Err(ReadOutputChunkError::Io(errno));
            }
        };
        if count == 0 {
            if total == 0 {
                return Err(ReadOutputChunkError::EndOfStream);
            }
            break;
        }
        total += count;
        poll_timeout_ms = 1;
    }
    Ok(total)
}

#[cfg(test)]
mod tests;
