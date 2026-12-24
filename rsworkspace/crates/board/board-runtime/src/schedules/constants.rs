pub(super) use crate::constants::VERCEL_OCCURRENCE;

use std::time::Duration;

/// The actor the schedule reactor writes revocations and cancellations as.
pub(super) const SCHEDULER_ACTOR: &str = "board.scheduler";
pub(super) const SCHEDULE_RETRIES: u32 = 3;
/// How long a step that records a schedule command may still be running it.
pub(super) const ATTEMPT_LEASE: Duration = Duration::from_secs(60);

/// Every Board schedule event, across boards.
pub(super) const SCHEDULE_EVENTS: &str = "trogonai.board.v1.events.*.schedule.*";
/// Where the scheduler rings a due occurrence, and the stream that keeps it until Board worked on it.
pub(super) const DUE_SUBJECT: &str = "board.schedule";
pub(super) const DUE_STREAM: &str = "BOARD_SCHEDULE_DUE";
/// Part of each alarm's id. An alarm keeps the settings it was created with, so changing what
/// Board sets on one needs a new version to reach occurrences that are already armed.
pub(super) const ALARM_ID_VERSION: &[u8] = b"2";
/// How late an alarm may still ring. A schedule is delivered late rather than never.
pub(super) const ALARM_CATCHUP: Duration = Duration::from_secs(10 * 365 * 24 * 60 * 60);
/// How long an occurrence another step is working on waits before it is looked at again.
pub(super) const RECHECK_DELAY: Duration = Duration::from_secs(1);

pub(super) const LEASE_BUCKET: &str = "BOARD_SCHEDULER_LEASE";
pub(super) const LEASE_KEY: &str = "active";
pub(super) const LEASE_TTL_SECONDS: u64 = 30;
pub(super) const LEASE_RENEW_SECONDS: u64 = 5;
pub(super) const LEASE_IO_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a Board that does not run the scheduler waits before it tries to take over.
pub(super) const STANDBY_DELAY: Duration = Duration::from_secs(5);
