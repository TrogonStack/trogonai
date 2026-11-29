use async_nats::jetstream;
use tracing::warn;
use trogon_sandbox_contract::LifecycleEvent;

use crate::store_lifecycle;

/// Publishes `event` on `subject` and waits for the stream to store it. A lifecycle event is telemetry, so an event
/// that is not stored is logged and never fails the lease.
pub async fn publish_lifecycle(js: &jetstream::Context, subject: &str, event: &LifecycleEvent) {
    if let Err(error) = store_lifecycle(js, subject, event).await {
        warn!(subject, %error, "failed to publish lifecycle event");
    }
}
