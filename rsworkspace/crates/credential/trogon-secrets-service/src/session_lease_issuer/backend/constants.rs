use std::time::Duration;

/// Upper bound on the interval between backend checks.
pub(super) const MAX_RECONCILE_INTERVAL: Duration = Duration::from_secs(54);
pub(super) const DEFAULT_RECONCILE_INTERVAL: Duration = Duration::from_secs(30);
pub(super) const DEFAULT_RECONCILE_TIMEOUT: Duration = Duration::from_secs(5);
