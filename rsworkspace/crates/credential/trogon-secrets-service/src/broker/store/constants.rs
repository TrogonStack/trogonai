/// JetStream stream holding acquisition events.
pub const ACQUISITION_STREAM: &str = "SECRETS_BROKER_ACQUISITION";

/// Subject prefix for acquisition events.
pub const ACQUISITION_SUBJECT_PREFIX: &str = "secrets.broker.acquisition";

/// JetStream stream holding custody operation events.
pub const CUSTODY_STREAM: &str = "SECRETS_BROKER_CUSTODY";

/// Subject prefix for custody operation events.
pub const CUSTODY_SUBJECT_PREFIX: &str = "secrets.broker.custody";

/// KV bucket holding the broker restore fence.
pub const RESTORE_FENCE_BUCKET: &str = "SECRETS_BROKER_RESTORE_FENCE";

/// Key of the restore fence inside its bucket.
pub const RESTORE_FENCE_KEY: &str = "restore-fence";
