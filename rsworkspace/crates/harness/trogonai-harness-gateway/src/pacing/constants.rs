use std::time::Duration;

/// The learned interval after a first refusal.
///
/// Long enough to clear a 20-requests-a-minute limit, the common free-tier
/// one, in one step.
pub(super) const LEARNED_START: Duration = Duration::from_secs(2);

/// The longest learned interval.
///
/// The same as the longest wait the turn's own recovery sits through between
/// attempts. A provider that needs more than this is enforcing a quota
/// window, which recovery pauses on instead.
pub(super) const LEARNED_MAX: Duration = Duration::from_secs(30);

/// Below this, a relaxing learned interval is dropped to nothing.
pub(super) const LEARNED_FLOOR: Duration = Duration::from_millis(250);
