use std::{num::NonZeroUsize, time::Duration};

pub const SEALING_DATA_KEYS_BUCKET: &str = "SEALING_DATA_KEYS";
pub(crate) const SESSION_EVENTS_STREAM: &str = "SESSION_EVENTS";
pub(crate) const FILES_OBJECT_BUCKET: &str = "files";
pub(crate) const MINIMUM_REPLICAS: usize = 3;
pub(crate) const READ_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const RECORD_LIMIT: NonZeroUsize = NonZeroUsize::MIN.saturating_add(256 * 1024 - 1);
pub(crate) const MAX_CAS_ATTEMPTS: usize = 8;
pub(crate) const MAX_GENERATION_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
pub(crate) const MAX_TIMESTAMP_SECONDS: u64 = 253_402_300_799;
pub(super) const MAX_KEK_REF_BYTES: usize = 4096;
pub(super) const MAX_WRAPPED_DEK_BYTES: usize = 65_536;
