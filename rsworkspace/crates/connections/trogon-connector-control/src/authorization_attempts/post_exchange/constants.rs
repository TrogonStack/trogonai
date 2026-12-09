use std::time::Duration;

pub(super) const POST_EXCHANGE_COMMAND_NAMESPACE: &str = "7a1c9f2e-5d4b-4e8a-9c3f-2b6d8e0a1f95";
pub(super) const SUBJECT_DOMAIN: &str = "secrets.v1";
pub(super) const SERVICE_NAME: &str = "SecretExchangeService";
/// How long one custody request waits for the secrets service.
pub const DEFAULT_CUSTODY_TIMEOUT: Duration = Duration::from_secs(2);
