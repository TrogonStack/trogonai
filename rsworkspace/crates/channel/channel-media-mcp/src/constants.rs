use std::time::Duration;

/// How long the tool waits for NATS when it starts.
pub(crate) const NATS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
