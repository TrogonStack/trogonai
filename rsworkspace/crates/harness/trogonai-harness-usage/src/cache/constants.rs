//! Constants for this module.

use std::time::Duration;

/// The directory under `~/.trogonai-agent` that holds the cache.
pub const DIR_NAME: &str = "usage-cache";
/// The version of the file format.
pub const SCHEMA_VERSION: u32 = 2;
pub(super) const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
pub(super) const LOCK_WAIT: Duration = Duration::from_secs(10);
