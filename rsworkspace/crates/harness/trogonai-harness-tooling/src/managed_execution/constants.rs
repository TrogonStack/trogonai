use std::time::Duration;

pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(10);

pub(super) const CAPTURED_STOP_SETTLE_TIMEOUT: Duration = Duration::from_millis(100);

/// A run's retained output gives `1 / RETAINED_HEAD_SHARE` of its allowance to
/// how the output began, and the rest to how it is ending.
///
/// The end carries the verdict more often than the start: a test runner's
/// summary, a loader's row count, the error that stopped a build.
pub(super) const RETAINED_HEAD_SHARE: usize = 3;
