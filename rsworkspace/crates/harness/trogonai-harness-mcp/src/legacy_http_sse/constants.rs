use super::Duration;

/// The one protocol version this transport speaks.
pub const PROTOCOL_VERSION: &str = "2024-11-05";

/// How long a caller waits between looks at a flag nothing signals.
pub(super) const REQUEST_POLL: Duration = Duration::from_millis(5);

/// How long a cancellation notification may take to reach the server.
pub(super) const CANCELLATION_TIMEOUT_MS: i64 = 100;

/// The longest `endpoint` event this transport will look at.
pub(super) const MAX_ENDPOINT_EVENT_BYTES: usize = 8192;
