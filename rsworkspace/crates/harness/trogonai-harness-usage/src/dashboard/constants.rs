//! Constants for this module.

/// How long after one plan-limits read the next turn may read them again, so
/// a run of quick turns does not ask after each.
pub(super) const PLAN_WATCH_FLOOR_MS: i64 = 2 * 60 * 1000;
