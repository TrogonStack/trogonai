use std::time::Duration;

pub const MAX_MANIFEST_BYTES: u64 = 65_536;
pub(crate) const CONTROL_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const MAX_FRAME: usize = 16 * 1024 * 1024;
pub(crate) const LEASE_PREFIX: &str = "guest-";

#[cfg(target_os = "macos")]
pub(crate) const NOFOLLOW: libc::c_int = libc::O_NOFOLLOW_ANY;
#[cfg(not(target_os = "macos"))]
pub(crate) const NOFOLLOW: libc::c_int = libc::O_NOFOLLOW;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) const SAMPLE_INTERVAL: Duration = Duration::from_millis(250);
