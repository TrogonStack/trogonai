use super::Duration;

/// How long one listen attempt is allowed to stay open.
pub(super) const LISTENER_LIFETIME_MS: u32 = u32::MAX;

/// [`LISTENER_LIFETIME_MS`] as the duration the transports take.
pub(super) const LISTENER_LIFETIME: Duration = Duration::from_millis(LISTENER_LIFETIME_MS as u64);

/// How often the wait between attempts looks at whether it has been given up
/// on.
pub(super) const STOP_POLL: Duration = Duration::from_millis(5);
