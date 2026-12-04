/// Default idle age before pooled connections are discarded.
pub(super) const DEFAULT_TTL_MS: i64 = 30_000;

/// How long teardown waits for an in-flight warm before abandoning the pool.
pub(super) const WARM_TEARDOWN_WAIT_MS: u64 = 500;
