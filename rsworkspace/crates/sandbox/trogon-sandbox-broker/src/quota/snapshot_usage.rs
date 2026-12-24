use serde::{Deserialize, Serialize};

use crate::constants::{DEFAULT_SNAPSHOT_BYTES_CAP, DEFAULT_SNAPSHOT_COUNT_CAP};

/// Snapshots a tenant holds. Stored; carries no caps, which come from [`SnapshotCaps`] when checking.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotUsage {
    pub count_used: u64,
    pub bytes_used: u64,
}

impl SnapshotUsage {
    pub fn is_empty(&self) -> bool {
        self.count_used == 0 && self.bytes_used == 0
    }
}

/// The snapshot caps a publication is checked against, read from the broker's configuration. Never stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotCaps {
    pub count: u64,
    pub bytes: u64,
}

impl Default for SnapshotCaps {
    fn default() -> Self {
        Self {
            count: DEFAULT_SNAPSHOT_COUNT_CAP,
            bytes: DEFAULT_SNAPSHOT_BYTES_CAP,
        }
    }
}
