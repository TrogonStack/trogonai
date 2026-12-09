use std::time::Duration;

/// Safety margin added to the maximum acknowledged grant expiry.
pub const NONCE_RETENTION_SAFETY_MARGIN: Duration = Duration::from_secs(60);
