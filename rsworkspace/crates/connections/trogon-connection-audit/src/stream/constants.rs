use std::time::Duration;

/// The connection audit stream. One stream holds the sensitive facts; the
/// Connection is the subject key.
pub const CONNECTION_AUDIT_STREAM_NAME: &str = "CONNECTION_AUDIT";
pub const CONNECTION_AUDIT_SUBJECT_PREFIX: &str = "connection-audit";
/// Lost acknowledgements are retried inside this window.
pub const CONNECTION_AUDIT_DUPLICATE_WINDOW: Duration = Duration::from_secs(120);
