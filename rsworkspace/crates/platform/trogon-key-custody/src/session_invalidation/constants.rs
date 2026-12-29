use std::time::Duration;

/// PLATFORM KV bucket that carries sealing-key invalidations (ADR 0083 Decision 7).
pub const SEALING_KEY_INVALIDATIONS_BUCKET: &str = "SEALING_KEY_INVALIDATIONS";

pub(crate) const SESSION_EVENTS_STREAM: &str = "SESSION_EVENTS";

/// History retained for each series key.
pub(crate) const HISTORY: i64 = 1;

/// Maximum age of an invalidation entry.
pub(crate) const MAX_AGE: Duration = Duration::from_secs(3600);

/// Production replica floor for the protected invalidation stream.
pub(crate) const MINIMUM_REPLICAS: usize = 3;

/// Idle Ready watches re-check stream health on this interval so a silent
/// disconnect cannot permanently authorize leases.
pub(crate) const HEALTH_PROBE_INTERVAL: Duration = Duration::from_secs(1);
