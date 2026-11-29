use super::*;

/// How long after a report that failed in a way worth retrying the next
/// attempt is due.
pub const NOTIFICATION_RETRY_DELAY: Duration = Duration::from_millis(25);
