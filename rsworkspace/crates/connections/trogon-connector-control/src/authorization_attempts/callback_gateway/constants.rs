use std::time::Duration;

/// `__Host-` requires Secure, Path=/ and no Domain.
pub const BROWSER_COOKIE_NAME: &str = "__Host-trogon_connector_oauth";
pub const BROWSER_COOKIE_MAX_AGE_SECONDS: u32 = 600;
pub(super) const BROWSER_COOKIE_BYTES: usize = 32;
pub(super) const INITIATOR_DOMAIN: &[u8] = b"connection-oauth-initiator-v1";
pub(super) const MAX_ATTEMPT_ID_LEN: usize = 256;
pub(super) const MAX_PROJECT_ID_LEN: usize = 256;
pub(super) const SUBJECT_DOMAIN: &str = "secrets.v1";
pub(super) const SERVICE_NAME: &str = "SecretExchangeService";
pub(super) const EXCHANGE_METHOD: &str = "ExchangeAuthorizationCode";
pub(super) const MAX_SEALED_MATERIAL_LEN: usize = 64 * 1024;
pub(super) const CAPSULE_REF_LEN: usize = 43;
pub const DEFAULT_EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const MAX_QUERY_LEN: usize = 8 * 1024;
pub(super) const MAX_STATE_LEN: usize = 4096;
pub(super) const MAX_CLIENT_ID_LEN: usize = 256;
pub(super) const MAX_CODE_LEN: usize = 4096;
pub(super) const MAX_ERROR_LEN: usize = 256;
pub(super) const MAX_ISSUER_LEN: usize = 2048;
pub(super) const MAX_SESSION_COMPONENT_LEN: usize = 256;
pub(super) const STATE_MAGIC: &[u8; 4] = b"tcs1";
pub(super) const STATE_DOMAIN: &[u8] = b"trogon.connector.oauth.state.v1";
pub(super) const SIGNATURE_LEN: usize = 64;
pub(super) const MAX_STATE_TOKEN_LEN: usize = 4096;
pub(super) const MAX_COMPONENT_LEN: usize = 1024;
