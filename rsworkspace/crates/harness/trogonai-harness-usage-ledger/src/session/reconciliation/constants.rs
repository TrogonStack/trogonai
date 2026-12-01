use std::time::Duration;

/// What a trace line from this module is filed under.
pub(super) const TRACE_SCOPE: &str = "session";

/// How many times a round of lookups is repeated before the session gives up.
pub const MAX_ATTEMPTS: usize = 30;

/// How long a round waits before asking again.
pub const RETRY_WAIT: Duration = Duration::from_secs(1);

/// How long the wait goes between checks for a caller that gave up.
pub(super) const RETRY_SLICE: Duration = Duration::from_millis(5);

/// How much time a host gives the current round before cancelling it at exit.
///
/// A one-shot host has to persist what a prompt produced without turning exit
/// into an API wait, so the round gets a drain and not a join.
pub const SHUTDOWN_BUDGET: Duration = Duration::from_millis(250);
