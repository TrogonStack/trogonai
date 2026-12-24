//! Constants for the `doctor` module.

/// How many session directories one `doctor` run inspects before it stops and
/// says it stopped.
pub(super) const DEFAULT_SESSION_DIAGNOSTICS_LIMIT: usize = 64;
