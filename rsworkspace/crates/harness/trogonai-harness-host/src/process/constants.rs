use std::time::Duration;

/// How long a process group is given to end itself after being asked politely.
///
/// One value lives here; every host that ends a group uses it.
pub const TERMINATION_GRACE: Duration = Duration::from_millis(250);

/// How long after a forced kill a run may wait for its pipes to drain.
///
/// A reader that outlasts this window is reported as output-incomplete rather than waited on
/// forever.
pub const TERMINATION_SETTLE_TIMEOUT: Duration = Duration::from_millis(5_000);
