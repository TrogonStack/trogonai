use std::time::Duration;

/// How long one poll request may take before it is abandoned.
pub const POLL_REQUEST_TIMEOUT: Duration = Duration::from_millis(15_000);

/// How long the wait between polls is broken into.
///
/// Short enough that a cancellation is noticed promptly, which is the only
/// reason the wait is sliced at all.
pub(super) const POLL_WAIT_SLICE: Duration = Duration::from_millis(100);

/// The longest gap between polls that can still be expressed in nanoseconds.
pub(super) const MAX_POLL_INTERVAL_MS: u64 = u64::MAX / 1_000_000;

/// How much longer to wait after the issuer asks to be polled less often.
pub(super) const SLOW_DOWN_STEP_MS: u64 = 5_000;

/// What a person is told while the poll waits, when pressing enter does nothing.
pub const WAITING_MESSAGE: &str = "Waiting for authentication...\n";

/// What a person is told when pressing enter opens the page for them.
pub const WAITING_MESSAGE_WITH_BROWSER: &str =
    "Waiting for authentication. press enter to open this in your browser, or use the URL manually.\n";
