use std::time::Duration;

pub(super) const CONFIG_BYTES: u64 = 64 * 1024;
pub(super) const CALL_BYTES: usize = 8 * 1024 * 1024;
pub(super) const MAX_WATCHES: usize = 32;
pub(super) const STARTUP: Duration = Duration::from_secs(15);
pub(super) const CAPACITY: usize = 16;
