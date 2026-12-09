use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;
use tracing::warn;

use super::constants::DEFAULT_PUBLISH_QUEUE;
use super::{ViolationPublishError, ViolationSink};

/// Publishes events on NATS from a task of its own, so a connection never
/// waits on the server.
///
/// The NATS client buffers what it cannot send yet, but once that buffer is
/// full, as it is a while into an outage, each publish waits for the server
/// to come back. Here an event goes into a queue of
/// [`DEFAULT_PUBLISH_QUEUE`] events instead, and one that finds the queue full
/// is dropped and counted; the next event that gets through logs how many were
/// dropped. Events keep their order.
///
/// Building one spawns its publisher, so it needs a Tokio runtime. The
/// publisher ends once the sink is dropped and its queue is drained.
pub struct NatsViolationSink {
    client: async_nats::Client,
    queue: mpsc::Sender<(String, Vec<u8>)>,
    dropped: Arc<AtomicU64>,
}

impl NatsViolationSink {
    pub fn new(client: async_nats::Client) -> Self {
        let (queue, mut pending) = mpsc::channel::<(String, Vec<u8>)>(DEFAULT_PUBLISH_QUEUE);
        let dropped = Arc::new(AtomicU64::new(0));
        let publisher = client.clone();
        let lost = Arc::clone(&dropped);
        tokio::spawn(async move {
            while let Some((subject, payload)) = pending.recv().await {
                if let Err(err) = publisher.publish(subject, payload.into()).await {
                    warn!(error = %err, "failed to publish egress event");
                }
                let lost = lost.swap(0, Ordering::Relaxed);
                if lost > 0 {
                    warn!(dropped = lost, "dropped egress events while the publish queue was full");
                }
            }
        });
        Self { client, queue, dropped }
    }
}

#[async_trait]
impl ViolationSink for NatsViolationSink {
    async fn publish(&self, subject: String, payload: Vec<u8>) -> Result<(), ViolationPublishError> {
        let max_payload = self.client.max_payload();
        if payload.len() > max_payload {
            return Err(ViolationPublishError(format!(
                "the event is {} bytes, past the server's {max_payload}",
                payload.len()
            )));
        }
        match self.queue.try_send((subject, payload)) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Err(TrySendError::Closed(_)) => Err(ViolationPublishError("the publisher has stopped".to_string())),
        }
    }
}
