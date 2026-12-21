use super::Duration;

pub(super) const TRACE_SCOPE: &str = "mcp";

/// How long a child has to stay up before the restarts it needed are forgotten.
pub(super) const STABLE_UPTIME_MS: i64 = 60_000;

/// The longest a restart waits for the one before it to have failed.
pub(super) const LONGEST_RESTART_DELAY_MS: u64 = 30_000;

/// How often a wait looks at whether it has been given up on.
pub(super) const BACKOFF_POLL: Duration = Duration::from_millis(50);
