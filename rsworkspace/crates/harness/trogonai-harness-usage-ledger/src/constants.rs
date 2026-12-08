//! Fixed numbers and names this part of the ledger is built around.

/// Why a `write!` into a `String` is expected to succeed.
pub(crate) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

pub(crate) const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Longest model slug a report will carry.
pub(crate) const MAX_MODEL_BYTES: usize = 1024;

/// Most distinct models one report will break down.
pub(crate) const MAX_MODELS: usize = 128;

/// What a report prints in place of a date it cannot name.
pub const UNKNOWN_DATE: &str = "Unknown";

/// Month names as a report abbreviates them.
pub(crate) const MONTH_NAMES: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
