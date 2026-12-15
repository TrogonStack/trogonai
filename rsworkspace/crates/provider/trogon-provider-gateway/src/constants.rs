use std::time::Duration;

pub(crate) const HOST_ENV: &str = "TROGON_PROVIDER_GATEWAY_HOST";
pub(crate) const PORT_ENV: &str = "TROGON_PROVIDER_GATEWAY_PORT";
pub(crate) const MAX_REQUEST_BYTES: u64 = 4 * 1024 * 1024;
pub(crate) use trogon_model_access::provider_connection::settings_rpc::{MAX_CONTROL_RECORD_BYTES, NATS_TIMEOUT};
pub(crate) const PROVIDER_TIMEOUT: Duration = Duration::from_secs(120);
pub(crate) const MAX_REGISTRATION_BYTES: u64 = 512 * 1024;
pub(crate) const VALIDATOR_TIMEOUT: Duration = Duration::from_secs(45);

pub(crate) const MAX_ACCESS_BYTES: u64 = 64 * 1024;
pub(crate) const CONNECTION_STREAM: &str = "PROVIDER_CONNECTIONS";
pub(crate) const CONNECTION_PREFIX: &str = "model-access.events.provider-connections";
pub(crate) const VALIDATION_COMMAND_STREAM: &str = "PROVIDER_VALIDATION_COMMANDS";
pub(crate) const VALIDATION_COMMAND_SUBJECTS: &str = "model-access.validation.commands.*.*";

pub(crate) const CREDENTIAL_SERVICE: &str = "ProviderCredentialService";
pub(crate) const CREDENTIAL_METHOD: &str = "ListEligibleCredentials";
pub(crate) const STATUS_METHOD: &str = "GetConnectionStatus";
pub(crate) const REGISTRATION_METHOD: &str = "RegisterConnection";
pub(crate) const VALIDATION_METHOD: &str = "ValidateConnection";
pub(crate) const ACTIVATION_METHOD: &str = "ActivateConnection";
pub(crate) const REVOCATION_METHOD: &str = "RevokeConnection";
