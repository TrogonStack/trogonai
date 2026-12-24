use super::Duration;

/// How long a request owner waits between looks at a flag nothing signals.
pub const REQUEST_POLL: Duration = Duration::from_millis(5);

/// How long a shutdown lets a server finish what it was saying.
pub const SHUTDOWN_GRACE: Duration = Duration::from_millis(1_000);

/// Process-exit drain window before killing an uncooperative child.
pub const IMMEDIATE_DRAIN: Duration = Duration::from_millis(50);

/// How long a shutdown waits after asking the child to end before forcing it.
pub const TERMINATION_GRACE: Duration = Duration::from_millis(1_000);

/// How long a cancellation notification may take to reach the pipe.
pub const CANCELLATION_WRITE_TIMEOUT: Duration = Duration::from_millis(100);

/// How long an answer to a server's own request may take to reach the pipe.
pub const SERVER_REQUEST_WRITE_TIMEOUT: Duration = Duration::from_millis(1_000);
