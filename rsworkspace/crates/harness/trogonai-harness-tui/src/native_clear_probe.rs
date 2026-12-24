//! State held while checking whether a terminal needs a native clear.
//!
//! The runtime owns the bytes that arrived while the cursor probe was outstanding, so they can
//! be replayed after the probe settles.

use crate::constants::MAX_INPUT_BYTES;
use core::num::NonZeroU16;

/// Failure returned when retaining bytes would exceed the probe's bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RetainError {
    /// The probe cannot hold any more input bytes.
    #[error("native clear probe input overflow")]
    InputOverflow,
}

/// Runtime state for a native terminal clear probe.
#[derive(Debug, Default)]
pub struct Runtime {
    expected_terminal_row: Option<NonZeroU16>,
    input: Vec<u8>,
    is_disabled: bool,
    late_response_pending: bool,
}

impl Runtime {
    /// Returns whether a probe is currently collecting input.
    #[must_use]
    pub const fn active(&self) -> bool {
        self.expected_terminal_row.is_some()
    }

    /// Returns whether probing has been disabled for this runtime.
    #[must_use]
    pub const fn disabled(&self) -> bool {
        self.is_disabled
    }

    /// Returns the terminal row recorded when the active probe began.
    ///
    /// Zero when no probe is active, which no reported cursor row matches.
    #[must_use]
    pub fn expected_row(&self) -> u16 {
        self.expected_terminal_row.map_or(0, NonZeroU16::get)
    }

    /// Returns the input retained since the active probe began.
    #[must_use]
    pub fn retained_input(&self) -> &[u8] {
        &self.input
    }

    /// Begins a probe and retains its first input byte.
    ///
    /// # Panics
    pub fn begin(&mut self, expected_row: u16, first_byte: u8) {
        assert!(!self.active());
        assert!(expected_row > 0);
        self.input.clear();
        self.input.push(first_byte);
        self.expected_terminal_row = NonZeroU16::new(expected_row);
        self.late_response_pending = false;
    }

    /// Returns whether `byte_len` more bytes fit in the bounded input buffer.
    #[must_use]
    pub fn can_retain_bytes(&self, byte_len: usize) -> bool {
        byte_len <= MAX_INPUT_BYTES.saturating_sub(self.input.len())
    }

    /// Retains bytes received while the probe is active.
    ///
    /// # Errors
    ///
    /// Returns [`RetainError::InputOverflow`] when the bounded input buffer
    /// would be exceeded.
    ///
    /// # Panics
    pub fn retain_bytes(&mut self, bytes: &[u8]) -> Result<(), RetainError> {
        assert!(self.active());
        if !self.can_retain_bytes(bytes.len()) {
            return Err(RetainError::InputOverflow);
        }
        self.input.extend_from_slice(bytes);
        Ok(())
    }

    /// Ends the active probe and returns the input retained for replay.
    ///
    /// # Panics
    pub fn settle(&mut self) -> &[u8] {
        assert!(self.active());
        self.expected_terminal_row = None;
        &self.input
    }

    /// Clears input after a settled probe.
    ///
    /// # Panics
    pub fn clear_settled_input(&mut self) {
        assert!(!self.active());
        self.input.clear();
    }

    /// Disables probing and records whether a late response is expected.
    pub fn disable(&mut self, await_late_response: bool) {
        self.is_disabled = true;
        self.late_response_pending = await_late_response;
    }

    /// Returns whether a late response is still being awaited.
    #[must_use]
    pub const fn awaiting_late_response(&self) -> bool {
        self.late_response_pending
    }

    /// Marks the late-response window as finished.
    pub fn finish_late_response(&mut self) {
        self.late_response_pending = false;
    }
}

#[cfg(test)]
#[path = "native_clear_probe_tests.rs"]
mod tests;
