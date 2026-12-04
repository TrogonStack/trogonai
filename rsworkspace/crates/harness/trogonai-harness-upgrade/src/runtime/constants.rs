use std::time::Duration;

/// How long a newly found version stays on screen before the download starts.
///
/// Long enough to read, short enough that nobody waits for it.
pub const FOUND_HOLD: Duration = Duration::from_millis(150);

/// What the temporary directory of a foreground upgrade is named after.
pub(crate) const TEMP_PREFIX: &str = "trogonai-upgrade";
