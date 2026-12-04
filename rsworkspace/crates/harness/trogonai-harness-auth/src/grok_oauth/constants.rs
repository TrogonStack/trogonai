use std::time::Duration;

pub(super) const TRACE_SCOPE: &str = "auth";

/// The Grok OAuth client id.
pub const CLIENT_ID: &str = "b1a00492-073a-47ea-816f-4c329264a828";

/// The Grok token endpoint.
pub const TOKEN_URL: &str = "https://auth.x.ai/oauth2/token";

/// The Grok issuer.
pub const ISSUER_URL: &str = "https://auth.x.ai";

/// The Grok userinfo endpoint.
pub const USERINFO_URL: &str = "https://auth.x.ai/oauth2/userinfo";

/// The scopes a browser sign-in asks for.
pub const BROWSER_SCOPE: &str = "openid profile email offline_access grok-cli:access api:access";

/// How long browser sign-in waits for a redirect.
pub const BROWSER_LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

/// The Grok token revocation endpoint.
pub const REVOKE_URL: &str = "https://auth.x.ai/oauth2/revoke";

pub(super) const E2E_TOKEN_URL_VARIABLE: &str = "TROGONAI_AGENT_E2E_GROK_TOKEN_URL";

pub(super) const E2E_USERINFO_URL_VARIABLE: &str = "TROGONAI_AGENT_E2E_GROK_USERINFO_URL";

pub(super) const E2E_REVOKE_URL_VARIABLE: &str = "TROGONAI_AGENT_E2E_GROK_REVOKE_URL";
