use std::time::Duration;

/// How long a handled message is remembered. Redelivery of one stream message
/// is bounded by the consumer (`max_deliver` times `ack_wait`, under an hour),
/// and a platform that retries a webhook gives up well within a day, so a day
/// outlives every way the same message can arrive twice.
pub(super) const HANDLED_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// How long an attachment's outcome, and so its media, is kept: long enough
/// for an agent to come back to a file it was sent within the month.
pub(super) const MEDIA_RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// How long a reader whose watch broke waits before watching again, so a
/// server that keeps ending watches is not asked for one in a tight loop.
pub(super) const REWATCH_PAUSE: Duration = Duration::from_millis(250);
