//! Constants for this module.

/// Largest usage response body accepted: three small meters.
pub const MAX_BODY_BYTES: usize = 16 * 1024;
pub(super) const USER_AGENT: &str = concat!("trogonai/", env!("CARGO_PKG_VERSION"));
pub(super) const HOUR_SECONDS: i64 = 3_600;
pub(super) const DAY_SECONDS: i64 = 24 * HOUR_SECONDS;
/// The meters the endpoint reports, in the order `/usage` shows them, with
/// the name each is shown under and the window it covers. The month is taken
/// as 30 days: the window only sizes the column, and the reset time is the
/// provider's own.
pub(super) const METERS: [(&str, &str, i64); 3] = [
    ("rolling", "5h", 5 * HOUR_SECONDS),
    ("weekly", "weekly", 7 * DAY_SECONDS),
    ("monthly", "monthly", 30 * DAY_SECONDS),
];
/// How much of a window is used before a warning is shown, in percent.
pub const WARN_PERCENT: f64 = 80.0;
pub(super) const MS_PER_MINUTE: i64 = 60_000;
pub(super) const MINUTES_PER_DAY: i64 = 24 * 60;
