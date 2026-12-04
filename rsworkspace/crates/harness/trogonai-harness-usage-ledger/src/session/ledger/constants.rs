/// The trace scope the ledger records what it loses track of under.
pub(super) const TRACE_SCOPE: &str = "session";

/// How many invocations may be in flight at once.
///
/// A ceiling rather than a growable list, because a runtime that has somehow started
/// sixty-five gateway calls without finishing any of them has lost track of its
/// own turns, and the ledger would rather say so than keep counting.
pub const MAX_ACTIVE_INVOCATIONS: usize = 64;
