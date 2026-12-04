//! Constants for the `entry::gateway_pool` module.

use std::time::Duration;

/// How many messages the deadline thread's release channel can hold; nothing is ever sent, the sender is only dropped.
pub(super) const RELEASE_CHANNEL_CAPACITY: usize = 1024;

/// How long one catalog fetch may run before it is abandoned as a retryable
/// transport failure.
pub(super) const CATALOG_DEADLINE: Duration = Duration::from_secs(30);
