/// Why a lifecycle event was not stored.
#[derive(Debug, thiserror::Error)]
pub enum LifecyclePublishError {
    #[error("the lifecycle event did not encode")]
    Encode(#[from] serde_json::Error),
    /// The event was not sent, or no stream acknowledged storing it.
    #[error("the lifecycle event was not stored")]
    Publish(#[from] async_nats::jetstream::context::PublishError),
}
