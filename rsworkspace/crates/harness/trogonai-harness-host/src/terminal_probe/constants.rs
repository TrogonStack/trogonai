use std::time::Duration;

/// Maximum time allowed for a cursor-position reply.
pub const CURSOR_QUERY_TIMEOUT: Duration = Duration::from_millis(100);

/// Maximum time allowed for an OSC 11 background-color reply.
pub const BACKGROUND_QUERY_TIMEOUT: Duration = Duration::from_millis(200);

/// The terminal cursor-position request.
pub const CURSOR_POSITION_QUERY: &[u8] = b"\x1b[6n";

/// The OSC 11 request for the terminal's background color.
pub const BACKGROUND_COLOR_QUERY: &[u8] = b"\x1b]11;?\x1b\\";
