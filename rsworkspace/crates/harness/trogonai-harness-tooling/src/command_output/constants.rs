pub(super) const ASCII_ESCAPE: &str = "an escape projection is ascii";

/// Maximum bytes added around unchanged stdout/stderr bodies by the
/// finished-result envelope.
pub const MAX_FOREGROUND_RESULT_ENVELOPE_BYTES: usize = "exit_code=-9223372036854775808\n".len()
    + "<stdout>\n".len()
    + "\n</stdout>\n".len()
    + "<stderr>\n".len()
    + "\n</stderr>\n".len();

pub(super) const ESCAPE_CAPACITY: usize = 64;

// Bound lookahead before a sink can observe cancellation or fill its window.
pub(super) const PLAIN_TEXT_BATCH_BYTES: usize = 1024;
