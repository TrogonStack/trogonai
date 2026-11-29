use std::time::Duration;

/// How long the thinking marker stays lit, and then dark.
///
/// One displayed second is one on-and-off period, so the marker relights
/// exactly as the seconds digit advances.
pub const ACTIVITY_BLINK_HALF_PERIOD: Duration = Duration::from_millis(500);

/// The width of the `• ` marker every other activity row carries.
pub(super) const MARKER_INDENT: &str = "  ";
