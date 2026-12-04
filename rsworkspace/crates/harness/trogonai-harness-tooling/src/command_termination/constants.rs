/// How long after the run's deadline a foreground supervisor may still be
/// winding down before a pending poll reads the run as timed out.
///
/// The parent's ready wait uses its own cadence in [`crate::foreground_session`]; this number
/// is only for termination while output is still being collected.
pub(super) const FOREGROUND_SUPERVISOR_HANDOFF_MS: i64 = 200;
