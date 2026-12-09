//! Closing the NATS connection at shutdown.

use async_nats::Client;
use std::time::Duration;
use tracing::warn;

/// Flushes the nacks and drains the connection, giving up after `limit`. With
/// the server gone, both wait for a reconnect that may never come, and a host
/// stuck there ignores every later signal.
pub async fn close_nats(client: Client, limit: Duration) {
    let closed = async {
        if let Err(e) = client.flush().await {
            warn!(error = %e, "failed to flush NATS on shutdown");
        }
        if let Err(e) = client.drain().await {
            warn!(error = %e, "failed to drain NATS on shutdown");
        }
    };
    if tokio::time::timeout(limit, closed).await.is_err() {
        warn!(
            ?limit,
            "NATS did not flush and drain in time (server unreachable?); exiting anyway"
        );
    }
}

#[cfg(test)]
mod tests;
