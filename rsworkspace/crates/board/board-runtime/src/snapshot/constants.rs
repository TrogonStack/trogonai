use std::num::NonZeroU64;

use trogon_decider_runtime::SnapshotCadence;

pub(crate) const PAGE: NonZeroU64 = NonZeroU64::new(64).unwrap();
pub(crate) const SNAPSHOT_CADENCE: SnapshotCadence = SnapshotCadence::EveryEvents(PAGE);
