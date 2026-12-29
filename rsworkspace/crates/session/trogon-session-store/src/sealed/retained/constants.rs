use std::num::NonZeroU64;
use std::time::Duration;

/// How many leading stream messages may be inspected before the scan fails closed.
pub const DEFAULT_MAX_PREFIX_SCAN: NonZeroU64 = NonZeroU64::new(65_536).expect("non-zero");

pub(super) const SESSION_EVENTS: &str = "SESSION_EVENTS";
pub(super) const READ_TIMEOUT: Duration = Duration::from_secs(5);
