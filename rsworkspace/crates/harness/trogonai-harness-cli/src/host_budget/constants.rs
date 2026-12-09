//! Constants for the `host_budget` module.

use std::time::Duration;

/// How long the harness waits for the daemon to answer a lease request.
pub(super) const REPLY_TIMEOUT: Duration = Duration::from_secs(2);
/// How long the lease waits for a daemon that went away to come back.
pub(super) const RECONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const RECONNECT_POLL: Duration = Duration::from_millis(100);
