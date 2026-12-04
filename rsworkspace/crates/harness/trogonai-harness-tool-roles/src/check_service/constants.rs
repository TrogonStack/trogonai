//! Ceilings on what a check runs and records.

use std::time::Duration;

/// Longest a declared check may run, whatever it declares.
pub const MAX_CHECK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Most bytes of output a receipt keeps.
pub const MAX_RECEIPT_OUTPUT_BYTES: usize = 16 * 1024;
pub(super) const MAX_PROGRAM_BYTES: u64 = 512 * 1024 * 1024;

pub(super) const RECEIPT_VERSION: u64 = 1;
/// Bytes in a SHA-256 digest.
pub(super) const DIGEST_BYTES: usize = 32;
