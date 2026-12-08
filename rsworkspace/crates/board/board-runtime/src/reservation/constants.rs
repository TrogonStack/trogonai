/// Attempts to decide a reservation before concluding it keeps changing under concurrent claims.
pub(super) const ATTEMPTS: usize = 16;
