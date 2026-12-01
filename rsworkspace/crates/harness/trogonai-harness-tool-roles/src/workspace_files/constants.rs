//! Limits for the workspace file adapter.

use std::num::NonZeroUsize;

/// How many entries one directory snapshot holds before it is refused.
pub(crate) const DEFAULT_DIRECTORY_SNAPSHOT_CAPACITY: NonZeroUsize = match NonZeroUsize::new(4096) {
    Some(capacity) => capacity,
    None => NonZeroUsize::MIN,
};
