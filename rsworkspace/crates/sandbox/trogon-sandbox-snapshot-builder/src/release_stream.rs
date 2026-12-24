use async_nats::jetstream::{self, consumer};
use trogon_sandbox_broker::lease_release_stream::ensure_lease_release_stream;

use crate::ReleaseStreamError;
use crate::constants::{RELEASE_ACK_WAIT, RELEASE_CONSUMER, RELEASE_MAX_ACK_PENDING};

/// Opens the builders' durable consumer on the lease release stream, creating the stream and the consumer when
/// missing. The stream keeps every release until a builder acknowledges it.
pub(crate) async fn open_release_consumer(
    js: &jetstream::Context,
) -> Result<consumer::PullConsumer, ReleaseStreamError> {
    let stream = ensure_lease_release_stream(js).await?;

    let consumer = stream
        .get_or_create_consumer(
            RELEASE_CONSUMER,
            consumer::pull::Config {
                durable_name: Some(RELEASE_CONSUMER.to_string()),
                ack_policy: consumer::AckPolicy::Explicit,
                ack_wait: RELEASE_ACK_WAIT,
                max_ack_pending: RELEASE_MAX_ACK_PENDING,
                max_deliver: -1,
                ..Default::default()
            },
        )
        .await?;
    let config = &consumer.cached_info().config;
    if !(config.ack_policy == consumer::AckPolicy::Explicit
        && config.durable_name.as_deref() == Some(RELEASE_CONSUMER)
        && config.deliver_policy == consumer::DeliverPolicy::All
        && !config.headers_only
        && config.max_deliver <= 0
        && !config.ack_wait.is_zero()
        && config.max_ack_pending > 0
        && config.inactive_threshold.is_zero())
    {
        return Err(ReleaseStreamError::IncompatibleConsumer);
    }
    Ok(consumer)
}
