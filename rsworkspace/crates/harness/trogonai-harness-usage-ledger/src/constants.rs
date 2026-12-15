//! Fixed numbers and names this part of the ledger is built around.

/// Why a `write!` into a `String` is expected to succeed.
pub(crate) const WRITE_CANNOT_FAIL: &str = "writing to a string cannot fail";

pub(crate) const CROCKFORD: &[u8; 32] = b"0123456789ABCDEFGHJKMNPQRSTVWXYZ";

/// Longest model slug a report will carry.
pub(crate) const MAX_MODEL_BYTES: usize = 1024;
