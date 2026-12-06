/// JetStream stream holding the native credential histories.
pub const CREDENTIAL_HISTORY_STREAM: &str = "SECRETS_CREDENTIAL_HISTORY";

/// Subject prefix for native credential history events.
pub const CREDENTIAL_HISTORY_SUBJECT_PREFIX: &str = "secrets.credentials.v1";

/// KV bucket holding credential history snapshots.
pub const CREDENTIAL_HISTORY_SNAPSHOT_BUCKET: &str = "SECRETS_CREDENTIAL_HISTORY_SNAPSHOTS";
