use std::time::Duration;

/// How long a test waits for a call that should have given up, so a missing deadline fails instead of hanging.
pub(crate) const GIVE_UP: Duration = Duration::from_secs(20);
