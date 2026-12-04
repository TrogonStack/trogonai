//! Constants for the `ask::mcp_bridge` module.

use std::time::Duration;

/// How often a call waiting for a server another call has borrowed looks
/// again.
pub(super) const LEASE_POLL: Duration = Duration::from_millis(10);
