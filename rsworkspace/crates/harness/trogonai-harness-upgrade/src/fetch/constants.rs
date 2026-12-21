/// The most of a loopback fixture's version response the runtime will read.
pub const MAX_LATEST_VERSION_BYTES: usize = 128;

pub(crate) const MAX_RELEASE_BYTES: usize = 256 * 1024;

/// The most of the stable release tag listing the runtime will read.
///
/// GitHub answers it in one unpaginated response of roughly a third of a KiB
/// per tag, so this holds a few thousand releases.
pub(crate) const MAX_RELEASE_TAGS_BYTES: usize = 1024 * 1024;

pub(crate) const REQUIRED_STATUS: u16 = 200;
