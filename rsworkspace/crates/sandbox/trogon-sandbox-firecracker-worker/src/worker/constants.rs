use std::time::Duration;

/// How often the worker republishes its capacity.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(10);

/// How long in-flight requests may keep running after shutdown starts before they are abandoned.
pub(super) const DRAIN_TIMEOUT: Duration = Duration::from_secs(300);
