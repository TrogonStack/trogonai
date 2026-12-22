pub const API_VERSION: &str = "trogonai.dev/v1alpha1";
pub const CAPABILITIES_PATH: &str = "/api/capabilities";
pub const RESOURCE_KIND: &str = "DashboardAuthentication";
/// Canonical public discovery path for the shared product-surface authentication contract.
pub const WELL_KNOWN_AUTHENTICATION_PATH: &str = "/.well-known/trogonai-authentication";
/// Compatibility path retained while clients migrate to the well-known discovery resource.
pub const AUTHENTICATION_CONFIG_PATH: &str = "/auth/config";
pub const DEFAULT_CALLBACK_PATH: &str = "/auth/callback";
pub const MIN_SESSION_AGE_SECONDS: u64 = 5 * 60;
pub const MAX_SESSION_AGE_SECONDS: u64 = 7 * 24 * 60 * 60;
