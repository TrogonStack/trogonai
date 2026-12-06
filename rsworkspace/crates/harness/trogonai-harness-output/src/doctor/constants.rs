pub(super) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

/// How many session directories one `doctor` run inspects before it stops and
/// says it stopped.
pub const DEFAULT_SESSION_DIAGNOSTICS_LIMIT: usize = 64;
