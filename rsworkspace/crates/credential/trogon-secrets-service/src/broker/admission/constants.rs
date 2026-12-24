use std::time::Duration;

pub(super) const MAX_CLOCK_SKEW: Duration = Duration::from_secs(30);

pub(crate) const DEFAULT_INVOCATION_WINDOW: Duration = Duration::from_secs(300);
