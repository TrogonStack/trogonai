use std::{num::NonZeroUsize, time::Duration};

pub const SEALING_DATA_KEYS_BUCKET: &str = "SEALING_DATA_KEYS";
pub(super) const MINIMUM_REPLICAS: usize = 3;
pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(5);
pub(super) const RECORD_LIMIT: NonZeroUsize = NonZeroUsize::MIN.saturating_add(256 * 1024 - 1);
pub(super) const MAX_CAS_ATTEMPTS: usize = 8;
pub(super) const MAX_GENERATION_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub(super) const MAX_TIMESTAMP_SECONDS: u64 = 253_402_300_799;
