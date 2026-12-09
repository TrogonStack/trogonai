use std::time::Duration;

pub(super) const SUBJECT_DOMAIN: &str = "secrets.v1";
pub(super) const SERVICE_NAME: &str = "SecretExchangeService";
pub(super) const DEFAULT_TIMEOUT: Duration = Duration::from_secs(2);
pub(super) const MAX_REQUEST_BYTES: usize = 16 * 1024;
