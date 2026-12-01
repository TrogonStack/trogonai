//! Constants for this module.

/// starts or fails. A manual refresh is never held by it.
pub const FLOOR_MS: i64 = 60_000;
/// The refresh period while the dashboard stays open.
pub const TIMER_MS: i64 = 15 * 60_000;

/// How often the runtime's own record is read again while the dashboard stays open:
/// every turn adds to it, and reading it costs no request.
pub const LOCAL_MS: i64 = 5_000;
