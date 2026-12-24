use std::time::Duration;

/// The longest version label the reported status carries.
pub const MAX_VERSION_LABEL_BYTES: usize = 32;

/// How long between one check and the next.
pub const CHECK_INTERVAL: Duration = Duration::from_secs(30 * 60);

/// How long after the runtime starts before the first check.
///
/// Long enough that starting the runtime is never competing with a download for the
/// network, and that somebody who opens the runtime to run one thing has finished.
pub const INITIAL_DELAY: Duration = Duration::from_secs(10);

/// The longest a wait goes without noticing it has been asked to stop.
pub const SLEEP_INCREMENT: Duration = Duration::from_millis(50);

/// What the temporary directory of a background upgrade is named after.
pub(crate) const TEMP_PREFIX: &str = "trogonai-auto-upgrade";
