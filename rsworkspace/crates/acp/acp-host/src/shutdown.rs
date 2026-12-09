//! Closing the NATS connection at shutdown.

use async_nats::Client;
use std::time::Duration;
use tracing::warn;

/// Flushes the nacks and drains the connection.
pub async fn close_nats(client: Client, _limit: Duration) {
    if let Err(e) = client.flush().await {
        warn!(error = %e, "failed to flush NATS on shutdown");
    }
    if let Err(e) = client.drain().await {
        warn!(error = %e, "failed to drain NATS on shutdown");
    }
}

#[cfg(test)]
mod tests;
