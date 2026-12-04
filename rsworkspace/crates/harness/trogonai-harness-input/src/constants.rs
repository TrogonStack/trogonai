//! Fixed values shared across the input crate.

use std::time::Duration;

/// The trace scope every line recorded by this crate is recorded under.
pub const TRACE_SCOPE: &str = "input";

/// How many file-picker rows may be copied into owned storage at once.
pub const CAPACITY: usize = 32;

/// Longest path the file index accepts.
pub const MAX_PATH_LEN: usize = 2048;

/// What a terminal sends to close a bracketed paste.
pub const PASTE_END_MARKER: &[u8] = b"\x1b[201~";

/// The escape byte that opens a terminal sequence.
pub const ESCAPE: u8 = 0x1b;

/// How long a first Ctrl-C stays a confirmation.
pub const CTRL_C_EXIT_WINDOW: Duration = Duration::from_millis(3000);

/// How long a first escape stays a confirmation.
pub const ESCAPE_CLEAR_WINDOW: Duration = Duration::from_millis(500);

/// How long a first escape stays an interrupt confirmation.
pub const ESCAPE_INTERRUPT_WINDOW: Duration = Duration::from_millis(1000);

/// How many edits are remembered.
pub const MAX_ENTRIES: usize = 100;

/// How much removed and inserted text is retained across all remembered edits.
pub const MAX_RETAINED_BYTES: usize = 1024 * 1024;

/// How many characters of pasted text stay visible in the field.
///
/// More than this collapses to a placeholder, which is expanded again before the
/// text is submitted.
pub const LARGE_PASTE_CHARACTER_THRESHOLD: usize = 1000;

/// The two things `/model`'s last stage can be set to, in list order.
pub const MODEL_PICKER_FAST_OPTIONS: [&str; 2] = ["normal", "fast"];

/// The command that opens the provider picker, trailing space included.
pub const PROVIDER_PREFIX: &str = "/provider ";

/// An alias that opens the same provider picker.
pub const LOGIN_PREFIX: &str = "/login ";

/// An alias that opens the same provider picker.
pub const SETUP_PREFIX: &str = "/setup ";

/// Every prefix that opens the provider picker, in search order.
pub const PROVIDER_PICKER_PREFIXES: [&str; 3] = [PROVIDER_PREFIX, LOGIN_PREFIX, SETUP_PREFIX];

/// The command that opens the model picker, trailing space included.
pub const MODEL_COMMAND_PREFIX: &str = "/model ";
