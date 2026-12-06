use std::time::Duration;

/// How long a browser that has connected has to finish asking and be answered.
pub(super) const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);

/// How long a connection may stay quiet before it is taken for a browser's
/// spare one and dropped.
pub(super) const SILENCE: Duration = Duration::from_millis(250);

/// How often the wait looks up from the socket to see whether it still matters.
pub(super) const POLL: Duration = Duration::from_millis(50);

/// The largest request a browser redirect may arrive as.
///
/// A redirect carries a code, a state and an issuer, and a browser adds a few
/// headers. Anything past this is not the request being waited for.
pub(super) const MAX_REQUEST_BYTES: usize = 16 * 1024;
