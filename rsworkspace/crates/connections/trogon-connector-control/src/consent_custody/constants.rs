use std::time::Duration;

pub(super) const SUBJECT_DOMAIN: &str = "secrets.v1";
pub(super) const SERVICE_NAME: &str = "SecretExchangeService";
pub(super) const OPEN_CAPSULE_METHOD: &str = "OpenTransactionCapsule";
/// How long one capsule open waits for custody.
pub const DEFAULT_CAPSULE_TIMEOUT: Duration = Duration::from_secs(2);
