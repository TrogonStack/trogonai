//! Switching a real terminal in and out of raw mode.

use std::time::Instant;

use rustix::termios::{self, ControlModes, InputModes, LocalModes, OptionalActions, SpecialCodeIndex, Termios};
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput};
use trogonai_harness_host::terminal_mode::{RawTerminalMode, TerminalMode, TerminalModeError};
use trogonai_harness_host::terminal_output::TerminalOutput;
use trogonai_harness_host::terminal_probe::{
    BACKGROUND_COLOR_QUERY, BACKGROUND_QUERY_TIMEOUT, CURSOR_POSITION_QUERY, CURSOR_QUERY_TIMEOUT, TerminalBackground,
    TerminalPosition, TerminalProbe, TerminalProbeError, parse_cursor_position, parse_terminal_background,
};

use crate::terminal_input::NativeTerminalInput;
use crate::terminal_output::NativeTerminalOutput;

/// Switches this process's own standard input in and out of raw mode.
#[derive(Debug, Clone, Copy, Default)]
pub struct NativeTerminalMode;

impl NativeTerminalMode {
    /// This process's own terminal, reached directly.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

impl TerminalProbe for NativeTerminalMode {
    fn stdin_is_interactive(&self) -> bool {
        termios::isatty(std::io::stdin())
    }

    fn query_cursor_position(&self) -> Result<TerminalPosition, TerminalProbeError> {
        let reply = exchange(CURSOR_POSITION_QUERY, CURSOR_QUERY_TIMEOUT, |bytes| {
            parse_cursor_position(bytes).is_some()
        })?;
        parse_cursor_position(&reply).ok_or(TerminalProbeError::InvalidResponse)
    }

    fn query_background(&self) -> Result<TerminalBackground, TerminalProbeError> {
        let reply = exchange(BACKGROUND_COLOR_QUERY, BACKGROUND_QUERY_TIMEOUT, |bytes| {
            bytes.ends_with(b"\x07") || bytes.ends_with(b"\x1b\\")
        })?;
        parse_terminal_background(&reply).ok_or(TerminalProbeError::InvalidResponse)
    }
}

impl TerminalMode for NativeTerminalMode {
    fn ensure_interactive(&self) -> Result<(), TerminalModeError> {
        if termios::isatty(std::io::stdin()) && termios::isatty(std::io::stdout()) {
            Ok(())
        } else {
            Err(TerminalModeError::NotATerminal)
        }
    }

    fn enter_raw(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        self.enter_raw_with(OptionalActions::Now)
    }

    fn enter_raw_flushing(&self) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        self.enter_raw_with(OptionalActions::Flush)
    }
}

fn exchange(
    request: &[u8],
    timeout: core::time::Duration,
    response_complete: impl Fn(&[u8]) -> bool,
) -> Result<Vec<u8>, TerminalProbeError> {
    exchange_io(
        &NativeTerminalOutput::new(),
        &NativeTerminalInput::new(),
        request,
        timeout,
        response_complete,
    )
}

/// Writes `request` and reads until `response_complete`, leaving every later
/// byte on `input`.
///
/// The cursor and background probes use this so a control reply is taken by
/// the host. Bytes that arrive after the reply stay available to the next
/// ordinary read.
fn exchange_io(
    output: &impl TerminalOutput,
    input: &impl TerminalInput,
    request: &[u8],
    timeout: core::time::Duration,
    response_complete: impl Fn(&[u8]) -> bool,
) -> Result<Vec<u8>, TerminalProbeError> {
    output
        .write_all(request)
        .map_err(|error| TerminalProbeError::Failed(error.to_string()))?;

    let deadline = Instant::now() + timeout;
    let mut reply = Vec::with_capacity(64);
    while reply.len() < 64 {
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(no_response_error(&reply));
        };
        if remaining.is_zero() {
            return Err(no_response_error(&reply));
        }
        let poll = input
            .poll_input(PollTimeout::Until(remaining))
            .map_err(|error| TerminalProbeError::Failed(error.to_string()))?;
        if poll.is_closed() {
            return Err(no_response_error(&reply));
        }
        if !poll.is_readable() {
            return Err(no_response_error(&reply));
        }

        let mut byte = [0u8; 1];
        let read = input
            .read(&mut byte)
            .map_err(|error| TerminalProbeError::Failed(error.to_string()))?;
        if read == 0 {
            return Err(no_response_error(&reply));
        }
        reply.push(byte[0]);
        if response_complete(&reply) {
            return Ok(reply);
        }
    }
    Err(TerminalProbeError::InvalidResponse)
}

fn no_response_error(reply: &[u8]) -> TerminalProbeError {
    if reply.is_empty() {
        TerminalProbeError::TimedOut
    } else {
        TerminalProbeError::InvalidResponse
    }
}

impl NativeTerminalMode {
    fn enter_raw_with(&self, action: OptionalActions) -> Result<Box<dyn RawTerminalMode>, TerminalModeError> {
        let original =
            termios::tcgetattr(std::io::stdin()).map_err(|error| TerminalModeError::Failed(error.to_string()))?;
        let mut raw = NativeRawTerminalMode { original, raw: false };
        raw.apply(action)?;
        crate::panic_terminal::register_raw_terminal(&raw.original);
        Ok(Box::new(raw))
    }
}

/// A real terminal held in raw mode, holding the attributes it had before.
#[derive(Debug, Clone)]
struct NativeRawTerminalMode {
    original: Termios,
    raw: bool,
}

impl RawTerminalMode for NativeRawTerminalMode {
    fn is_raw(&self) -> bool {
        self.raw
    }

    fn restore(&mut self) -> Result<(), TerminalModeError> {
        if !self.raw {
            return Ok(());
        }
        self.raw = false;
        termios::tcsetattr(std::io::stdin(), OptionalActions::Flush, &self.original)
            .map_err(|error| TerminalModeError::Failed(error.to_string()))
    }

    fn reapply(&mut self) -> Result<(), TerminalModeError> {
        self.apply(OptionalActions::Now)
    }
}

impl NativeRawTerminalMode {
    fn apply(&mut self, action: OptionalActions) -> Result<(), TerminalModeError> {
        let mut raw = self.original.clone();
        raw.input_modes.remove(
            InputModes::BRKINT
                | InputModes::ICRNL
                | InputModes::INPCK
                | InputModes::ISTRIP
                | InputModes::IXON
                | InputModes::IXOFF,
        );
        raw.control_modes.remove(ControlModes::CSIZE);
        raw.control_modes.insert(ControlModes::CS8);
        raw.local_modes
            .remove(LocalModes::ECHO | LocalModes::ICANON | LocalModes::IEXTEN | LocalModes::ISIG);
        raw.special_codes[SpecialCodeIndex::VMIN] = 1;
        raw.special_codes[SpecialCodeIndex::VTIME] = 0;
        termios::tcsetattr(std::io::stdin(), action, &raw)
            .map_err(|error| TerminalModeError::Failed(error.to_string()))?;
        self.raw = true;
        Ok(())
    }
}

impl Drop for NativeRawTerminalMode {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[cfg(test)]
mod tests;
