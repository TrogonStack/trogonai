//! Module constants.

/// The lock here is only ever held across map lookups and short field writes.
pub(super) const LOCK_POISONED: &str = "outbound request lock poisoned by a panicking holder";

/// How many outbound requests may be awaiting a client answer at once.
pub const MAX_PENDING_OUTBOUND: usize = 32;
