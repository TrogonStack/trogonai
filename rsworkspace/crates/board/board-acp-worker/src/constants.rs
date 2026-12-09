use std::time::Duration;

/// Pause after a failed claim or a lost lease before claiming again.
pub(crate) const RETRY_AFTER: Duration = Duration::from_secs(5);
