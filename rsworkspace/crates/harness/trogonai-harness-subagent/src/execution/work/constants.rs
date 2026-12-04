/// The reason recorded when a turn is paused for recovery rather than failed.
pub(super) const RECOVERY_PAUSED_REASON: &str = "model response recovery paused; resume this subagent to continue";

/// The reason recorded when a restart interrupts work that was in flight.
pub(super) const RESTART_INTERRUPTED_REASON: &str = "interrupted by process restart";

/// The reason recorded when admission refuses to run a queued turn.
///
/// They are not one value: this one is committed to the record, that one is traced.
pub(super) const ADMISSION_FAILED_REASON: &str = "admission_failed";
