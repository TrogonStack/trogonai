use std::time::Duration;

pub(crate) const MAX_BUFFER_BYTES: u32 = 64 << 20;
pub(crate) const MAX_DISPATCH_BYTES: u64 = 128 << 20;
pub(crate) const MAX_GROUPS: u64 = 65_536;
pub(crate) const GPU_TIMEOUT: Duration = Duration::from_secs(5);
