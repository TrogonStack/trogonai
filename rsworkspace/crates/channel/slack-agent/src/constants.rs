use std::time::Duration;

/// Timeout for the `stream.start` Core NATS request/reply round-trip.
pub const STREAM_START_TIMEOUT: Duration = Duration::from_secs(10);

/// Name of the JetStream KV bucket that stores conversation histories.
pub const CONVERSATION_KV_BUCKET: &str = "slack-conversations";

/// Name of the JetStream KV bucket that stores per-user settings.
pub const USER_SETTINGS_KV_BUCKET: &str = "slack-user-settings";
