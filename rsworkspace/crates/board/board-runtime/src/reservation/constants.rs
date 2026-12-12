/// Attempts to decide a reservation before concluding it keeps changing under concurrent claims.
pub(super) const ATTEMPTS: usize = 16;

/// Concurrent writes a share may lose to before it reports the conflict.
pub(super) const SHARE_CONFLICT_RETRIES: u32 = 16;
