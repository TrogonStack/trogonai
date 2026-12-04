//! Constants for the `ask::run::run_deadline` module.

use std::time::Duration;

/// How often the watcher looks at the clock and at whether the run is over.
pub(super) const POLL_INTERVAL: Duration = Duration::from_millis(10);
