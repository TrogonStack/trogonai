use std::time::Duration;

/// How long a recovered route says so before taking itself down.
pub const RECOVERED_STATUS_VISIBLE: Duration = Duration::from_millis(1_500);
