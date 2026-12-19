//! Bounded NATS teardown for the command-line servers.

use std::time::Duration;

use async_nats::Client;
use tracing::warn;

/// How long shutdown waits for NATS to acknowledge the final flush and drain.
pub(crate) const NATS_CLOSE_GRACE: Duration = Duration::from_secs(1);

/// Flushes pending acknowledgements and drains the connection, giving up after
/// `limit`. With the server gone, both operations wait for a reconnect that may
/// never come, so the bound is what lets the process exit.
pub(crate) async fn close_nats(client: Client, limit: Duration) {
    let closed = async {
        if let Err(error) = client.flush().await {
            warn!(%error, "failed to flush NATS on shutdown");
        }
        if let Err(error) = client.drain().await {
            warn!(%error, "failed to drain NATS on shutdown");
        }
    };
    if tokio::time::timeout(limit, closed).await.is_err() {
        warn!(
            ?limit,
            "NATS did not flush and drain in time (server unreachable?); exiting anyway"
        );
    }
}
