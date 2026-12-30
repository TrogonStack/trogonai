use std::time::Duration;

/// How long the command waits for the operator NATS connection.
pub(super) const NATS_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Exact grant facts and receipts fit well under the KV value limit.
pub(super) const MAX_FACTS_BYTES: u64 = 4096;
