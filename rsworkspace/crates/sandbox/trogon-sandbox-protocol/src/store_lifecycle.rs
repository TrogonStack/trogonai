use async_nats::jetstream;
use trogon_sandbox_contract::LifecycleEvent;

use crate::LifecyclePublishError;

/// Publishes `event` on `subject` and waits until a stream acknowledges storing it.
pub async fn store_lifecycle(
    js: &jetstream::Context,
    subject: &str,
    event: &LifecycleEvent,
) -> Result<(), LifecyclePublishError> {
    let payload = serde_json::to_vec(event)?;
    js.publish(subject.to_owned(), payload.into()).await?.await?;
    Ok(())
}
