/// Ceiling on an error line shown to a person.
pub(super) const MAX_PUBLISHED_ERROR_BYTES: usize = 1024;

/// Ceiling on a diagnostic kept for a retry policy.
pub(super) const MAX_RECOVERY_DIAGNOSTIC_BYTES: usize = 600;
