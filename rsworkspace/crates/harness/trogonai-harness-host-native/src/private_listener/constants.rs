use std::time::Duration;

/// How often a deadline-bound accept checks whether a connection has arrived.
///
/// Only accept polls on a fixed interval: a read has the socket's own
/// deadline to block on, and does not need to wake up to ask.
pub(super) const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(5);

/// How often a deadline-bound dial retries a connect that was just refused.
pub(super) const CONNECT_POLL_INTERVAL: Duration = Duration::from_millis(10);
