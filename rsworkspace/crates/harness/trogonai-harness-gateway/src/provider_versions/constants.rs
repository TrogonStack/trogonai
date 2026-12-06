use std::time::Duration;

/// How long a cached version is trusted before another lookup is tried.
pub const REFRESH_INTERVAL: Duration = Duration::from_millis(60_000);

/// The most of a cache file the runtime will read.
pub(super) const MAX_CACHE_BYTES: usize = 256;

/// Name of the directory holding cached versions, inside the profile.
pub(super) const CACHE_DIR: &str = "provider-versions";

/// What a trace line from this module is filed under.
pub(super) const TRACE_SCOPE: &str = "models";

pub(super) const WRITE_CANNOT_FAIL: &str = "writing into a string cannot fail";
