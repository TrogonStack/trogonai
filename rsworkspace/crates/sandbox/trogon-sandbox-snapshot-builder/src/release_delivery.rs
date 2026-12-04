use std::time::{Duration, SystemTime};

use async_nats::jetstream::{self, AckKind};
use tokio::task::JoinHandle;
use tracing::warn;

/// A release taken from the release stream. Until it is finished, it tells the stream the builder is still working
/// on it, so the stream delivers a release again only when the builder holding it stopped.
pub(crate) struct ReleaseDelivery {
    message: jetstream::Message,
    heartbeat: JoinHandle<()>,
    /// Whether an earlier delivery of this release went unacknowledged until its ack wait ran out.
    pub(crate) redelivered: bool,
    /// When the stream stored the release. The release's own `released_at` wins; this covers older brokers.
    pub(crate) stored_at: SystemTime,
    /// Releases still waiting in the stream behind this one.
    pub(crate) pending: u64,
}

impl ReleaseDelivery {
    pub(crate) fn start(message: jetstream::Message, heartbeat_every: Duration) -> Self {
        let (redelivered, stored_at, pending) = match message.info() {
            Ok(info) => (info.delivered > 1, SystemTime::from(info.published), info.pending),
            Err(_) => (false, SystemTime::now(), 0),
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
            redelivered,
            stored_at,
            pending,
        }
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

    /// Leaves the release in the stream, to be delivered again after `delay`.
    pub(crate) async fn retry_later(self, delay: Duration) {
        self.heartbeat.abort();
        if let Err(error) = self.message.double_ack_with(AckKind::Nak(Some(delay))).await {
            warn!(%error, "lease release not returned to the stream; it will be delivered after its ack wait");
        }
    }
}

impl Drop for ReleaseDelivery {
    fn drop(&mut self) {
        self.heartbeat.abort();
    }
}
