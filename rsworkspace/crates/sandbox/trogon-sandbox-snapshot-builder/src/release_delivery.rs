use std::time::{Duration, SystemTime};

use async_nats::jetstream::{self, AckKind};
use tokio::task::JoinHandle;
use tracing::warn;

use crate::constants::{RELEASE_MAX_DELIVERIES, RELEASE_REDELIVERY_DELAY, RELEASE_REDELIVERY_MAX_DELAY};

/// A release taken from the release stream. Until it is finished, it tells the stream the builder is still working
/// on it, so the stream delivers a release again only when the builder holding it stopped.
pub(crate) struct ReleaseDelivery {
    message: jetstream::Message,
    heartbeat: JoinHandle<()>,
    /// How many times the stream has delivered this release, this delivery included.
    delivered: i64,
    /// When the stream stored the release. The release's own `released_at` wins; this covers older brokers.
    pub(crate) stored_at: SystemTime,
    /// Releases still waiting in the stream behind this one.
    pub(crate) pending: u64,
}

impl ReleaseDelivery {
    pub(crate) fn start(message: jetstream::Message, heartbeat_every: Duration) -> Self {
        let (delivered, stored_at, pending) = match message.info() {
            Ok(info) => (info.delivered, SystemTime::from(info.published), info.pending),
            Err(_) => (1, SystemTime::now(), 0),
        };
        let beating = message.clone();
        let heartbeat = tokio::spawn(async move {
            loop {
                tokio::time::sleep(heartbeat_every).await;
                if let Err(error) = beating.ack_with(AckKind::Progress).await {
                    warn!(%error, "lease release progress not sent");
                }
            }
        });
        Self {
            message,
            heartbeat,
            delivered,
            stored_at,
            pending,
        }
    }

    /// Whether an earlier delivery of this release was returned to the stream or went unacknowledged.
    pub(crate) fn redelivered(&self) -> bool {
        self.delivered > 1
    }

    /// Whether this release has been delivered as often as a release may be returned to the stream.
    pub(crate) fn exhausted(&self) -> bool {
        self.delivered >= RELEASE_MAX_DELIVERIES
    }

    pub(crate) fn payload(&self) -> &[u8] {
        &self.message.payload
    }

    /// Acknowledges the release, after stopping the heartbeat so no progress follows the acknowledgement. A lost
    /// acknowledgement delivers it again, which resumes from the capture's accounting record instead of exporting
    /// twice.
    pub(crate) async fn finish(self) {
        self.heartbeat.abort();
        if let Err(error) = self.message.double_ack().await {
            warn!(%error, "lease release acknowledgement failed; it will be delivered again");
        }
    }

    /// Leaves the release in the stream, to be delivered again after a wait that doubles with each delivery, so a
    /// long outage of a store the release needs does not repeat its work every few seconds.
    pub(crate) async fn retry_later(self) {
        self.heartbeat.abort();
        let delay = redelivery_delay(self.delivered);
        if let Err(error) = self.message.double_ack_with(AckKind::Nak(Some(delay))).await {
            warn!(%error, "lease release not returned to the stream; it will be delivered after its ack wait");
        }
    }
}

/// The wait before delivering a release again after its `delivered`-th delivery was returned to the stream.
fn redelivery_delay(delivered: i64) -> Duration {
    let doublings = u32::try_from(delivered.saturating_sub(1)).unwrap_or(u32::MAX).min(16);
    RELEASE_REDELIVERY_DELAY
        .saturating_mul(1 << doublings)
        .min(RELEASE_REDELIVERY_MAX_DELAY)
}

impl Drop for ReleaseDelivery {
    fn drop(&mut self) {
        self.heartbeat.abort();
    }
}

#[cfg(test)]
mod tests;
