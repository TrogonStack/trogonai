use std::time::Duration;

/// How long one capsule call may run before it answers `UNAVAILABLE`.
pub const CAPSULE_DEADLINE: Duration = Duration::from_millis(1500);
