/// The generic-password service name for a stored OAuth session.
///
/// Mirrors `native_keychain.oauth_session_service_name`.
pub const OAUTH_SESSION_SERVICE_NAME: &str = "TROGONAI_OAUTH_SESSION_V1";

/// The largest session record the keychain path accepts.
///
/// Mirrors `native_keychain.max_oauth_session_bytes`.
pub const MAX_OAUTH_SESSION_BYTES: usize = 64 * 1024;

/// When set to `1` or `true`, macOS keychain storage is not selected.
///
/// Mirrors `native_keychain.isDisabled`.
pub const KEYCHAIN_DISABLE_VARIABLE: &str = "TROGONAI_AGENT_DISABLE_KEYCHAIN";
