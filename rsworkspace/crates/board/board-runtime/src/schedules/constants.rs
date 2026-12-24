pub(super) use crate::constants::VERCEL_OCCURRENCE;

use std::time::Duration;

/// The actor the schedule reactor writes revocations and cancellations as.
pub(super) const SCHEDULER_ACTOR: &str = "board.scheduler";
/// Every Board schedule event, across boards.
pub(super) const SCHEDULE_EVENTS: &str = "trogonai.board.v1.events.*.schedule.*";
pub(super) const SCHEDULE_RETRIES: u32 = 3;
/// How long a step that records a schedule command may still be running it.
pub(super) const ATTEMPT_LEASE: Duration = Duration::from_secs(60);
