use std::time::Duration;

/// How long to wait for the next byte of an escape sequence.
pub(super) const ESCAPE_POLL: Duration = Duration::from_millis(25);

/// Maximum terminal-input bytes read in one polling pass.
pub const KEY_READ_CAPACITY: usize = 8;

pub(super) const ESCAPE: u8 = 0x1b;
