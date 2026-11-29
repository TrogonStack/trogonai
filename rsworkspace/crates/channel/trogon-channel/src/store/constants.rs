use std::time::Duration;

/// How long a handled message is remembered. Redelivery of one stream message
/// is bounded by the consumer (`max_deliver` times `ack_wait`, under an hour),
/// and a platform that retries a webhook gives up well within a day, so a day
/// outlives every way the same message can arrive twice.
pub(super) const HANDLED_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);
