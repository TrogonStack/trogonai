use std::time::Duration;

pub(super) const CALL_LIMIT: Duration = Duration::from_secs(5);
pub(super) const QUEUE: &str = "session-event-leases";
