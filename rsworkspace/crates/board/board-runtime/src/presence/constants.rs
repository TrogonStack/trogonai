use std::time::Duration;

pub(super) const BUCKET: &str = "board-agent-presence";

/// How long after it last asked an agent still counts as available. Longer than the 20 seconds
/// between one worker poll and the next.
pub(super) const AVAILABLE_FOR: Duration = Duration::from_secs(30);

/// How often a waiting claim writes that it is still there.
pub(super) const REFRESH_EVERY_MS: u64 = 10_000;
