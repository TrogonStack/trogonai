pub(super) use crate::constants::VERCEL_OCCURRENCE;

/// The actor the schedule reactor writes revocations and cancellations as.
pub(super) const SCHEDULER_ACTOR: &str = "board.scheduler";
pub(super) const SCHEDULE_RETRIES: u32 = 3;
