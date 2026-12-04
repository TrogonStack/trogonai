/// What every marker starts with, so a file from an older runtime is not misread.
pub(super) const MARKER_PREFIX: &str = "v1 ";

/// The most a marker can hold: the prefix, a timestamp, and the newline.
pub const MAX_USAGE_RECOVERY_MARKER_BYTES: usize = MARKER_PREFIX.len() + 20 + 1;

/// The most markers the runtime will read out of the directory before refusing it.
pub const MAX_USAGE_RECOVERY_SESSIONS: usize = 512;
