use std::time::Duration;

/// How often a wait with nothing to signal it looks at the clock.
pub const DRAIN_POLL: Duration = Duration::from_millis(1);
