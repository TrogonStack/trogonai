use std::time::Duration;

/// How long a fetched page stays worth serving.
pub const TIME_TO_LIVE: Duration = Duration::from_secs(15 * 60);

/// How many pages the cache keeps before it starts forgetting.
pub const DEFAULT_MAX_ENTRIES: usize = 1024;

/// How much bookkeeping the cache holds before it starts forgetting.
pub const DEFAULT_MAX_METADATA_BYTES: usize = 4 * 1024 * 1024;

/// How much converted text the cache holds before it starts forgetting.
pub const DEFAULT_MAX_CONVERTED_BYTES: usize = 50 * 1024 * 1024;

/// What one entry's bookkeeping costs before its strings are counted.
pub(super) const ENTRY_OVERHEAD_BYTES: usize = 32;
