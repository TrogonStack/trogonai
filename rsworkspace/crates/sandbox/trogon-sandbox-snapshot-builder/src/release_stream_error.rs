use async_nats::jetstream::stream::ConsumerError;
use trogon_sandbox_broker::lease_release_stream::LeaseReleaseStreamError;

/// Why the builder could not open its consumer on the lease release stream.
#[derive(Debug, thiserror::Error)]
pub enum ReleaseStreamError {
    #[error(transparent)]
    Stream(#[from] LeaseReleaseStreamError),
    #[error("lease release consumer unavailable: {0}")]
    Consumer(#[from] ConsumerError),
    #[error("lease release consumer has incompatible acknowledgement or delivery bounds")]
    IncompatibleConsumer,
}
