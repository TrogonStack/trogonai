use super::*;

/// The schema generation written by current ports.
pub const SCHEMA_VERSION: u64 = 2;

/// The most children one parent registry may carry.
pub const MAX_CHILDREN: usize = 256;

/// The most bytes a persisted registry may take.
pub const MAX_STATE_BYTES: usize = 512 * 1024;

pub(super) const STATE_FILE: &str = "children.json";

pub(super) const LOCK_FILE: &str = "children.lock";

pub(super) const LOCK_DEADLINE: Duration = Duration::from_millis(2_000);
