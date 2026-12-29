use std::time::Duration;

/// Upper bound for how long a lease may remain live from admit time.
pub const MAX_REVISION_SOURCE_LEASE_TTL: Duration = Duration::from_secs(60 * 60);

/// Default bound for one reader re-read and for end-to-end admit.
pub const DEFAULT_REVISION_SOURCE_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Default gap between retained observation re-reads for one pin.
pub const DEFAULT_REVISION_SOURCE_OBSERVE_INTERVAL: Duration = Duration::from_millis(250);

/// Limit the number of polling tasks a single source and its clones retain.
pub(super) const MAX_OBSERVATIONS: usize = 256;
