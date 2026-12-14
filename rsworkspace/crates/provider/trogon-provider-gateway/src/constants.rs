use std::time::Duration;

pub(crate) const HOST_ENV: &str = "TROGON_PROVIDER_GATEWAY_HOST";
pub(crate) const PORT_ENV: &str = "TROGON_PROVIDER_GATEWAY_PORT";
pub(crate) const MAX_REQUEST_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) const NATS_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const MAX_REGISTRATION_BYTES: u64 = 512 * 1024;
pub(crate) const MAX_CONTROL_RECORD_BYTES: u64 = 4096;
pub(crate) const VALIDATOR_TIMEOUT: Duration = Duration::from_secs(45);
