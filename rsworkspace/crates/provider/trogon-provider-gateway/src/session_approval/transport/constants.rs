//! Bounded dial budget for one approval-publisher connection.

use std::time::Duration;

/// Same first-connect budget as other provider NATS one-shot clients.
pub(super) const NATS_TIMEOUT: Duration = Duration::from_secs(10);
