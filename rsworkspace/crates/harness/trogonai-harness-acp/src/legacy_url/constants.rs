pub(super) const LOCK_POISONED: &str = "pending legacy URL lock poisoned by a panicking holder";

/// How long a reserved legacy URL question stays answerable.
pub(super) const LEGACY_URL_COMPLETION_TIMEOUT_MS: i64 = 10 * 60 * 1000;
