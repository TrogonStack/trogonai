use std::num::{NonZeroU32, NonZeroU64};

use trogon_decider_runtime::{ConflictRetryLimit, SnapshotCadence};

pub(crate) const PAGE: NonZeroU64 = NonZeroU64::new(64).unwrap();
pub(super) const SNAPSHOT_CADENCE: SnapshotCadence = SnapshotCadence::EveryEvents(PAGE);
pub(super) const TENANT_RETRIES: ConflictRetryLimit = ConflictRetryLimit::new(NonZeroU32::new(10).unwrap());
