//! Constants for the `native_storage` module.

use std::time::Duration;

pub(super) const MAX_VALUE_BYTES: usize = 8 * 1024 * 1024;

pub(super) const OAUTH_LOCK_DEADLINE: Duration = Duration::from_secs(2);

pub(super) const OAUTH_LOCK_FILE: &str = "api-key.lock";

/// The most bytes the application receipts document may hold.
pub(super) const MAX_BYTES: usize = 512 * 1024;

/// The most receipts the application receipts document may retain.
pub(super) const MAX_RECEIPTS: usize = 256;
