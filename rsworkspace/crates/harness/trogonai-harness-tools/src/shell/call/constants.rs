/// What a still-running run says when it was asked to wait longer than a run
/// may: the cap is kept so a run returns its first output promptly, and the
/// model learns the wait was cut instead of guessing why it came back early.
pub(super) const SHORTENED_RUN_NOTICE: &str =
    "A run waits at most 30000 ms, so this call returned before the yield_time_ms it asked for.";
