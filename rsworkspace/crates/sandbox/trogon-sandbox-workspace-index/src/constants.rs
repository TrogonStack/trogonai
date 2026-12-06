/// Bounds the authenticated worker-to-guest preparation request.
pub const MAX_INDEX_PREPARATION_BYTES: usize = 512 * 1024;

#[cfg(all(target_os = "macos", feature = "native"))]
use rustix::fs::OFlags;

#[cfg(all(target_os = "macos", feature = "native"))]
pub(crate) const MAX_INDEX_BYTES: usize = 256 * 1024;
#[cfg(all(target_os = "macos", feature = "native"))]
pub(crate) const MAX_TRACKED_FILES: usize = 4096;
#[cfg(all(target_os = "macos", feature = "native"))]
pub(crate) const GIT_INDEX: &str = "index";
#[cfg(all(target_os = "macos", feature = "native"))]
pub(crate) const GIT_INDEX_LOCK: &str = "index.lock";
#[cfg(all(target_os = "macos", feature = "native"))]
pub(crate) const DIRECTORY: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);
#[cfg(all(target_os = "macos", feature = "native"))]
pub(crate) const METADATA_FILE: OFlags = OFlags::RDONLY
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK)
    .union(OFlags::CLOEXEC);
