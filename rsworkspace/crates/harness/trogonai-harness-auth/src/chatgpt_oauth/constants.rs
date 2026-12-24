use std::time::Duration;

pub(super) const TRACE_SCOPE: &str = "auth";

/// The Codex OAuth client id.
pub const CLIENT_ID: &str = "app_EMoamEEZ73f0CkXaXp7hrann";

/// The Codex token endpoint.
pub const TOKEN_URL: &str = "https://auth.openai.com/oauth/token";

/// The Codex issuer.
pub const ISSUER_URL: &str = "https://auth.openai.com";

/// The scopes a browser sign-in asks for.
pub const BROWSER_SCOPE: &str = "openid profile email offline_access api.connectors.read api.connectors.invoke";

/// The pinned ports a production callback may bind when E2E overrides are off.
pub const BROWSER_CALLBACK_PORTS: [u16; 2] = [1455, 1457];

/// How long browser sign-in waits for a redirect.
pub const BROWSER_LOGIN_TIMEOUT: Duration = Duration::from_secs(5 * 60);

pub(super) const E2E_TOKEN_URL_VARIABLE: &str = "TROGONAI_AGENT_E2E_CHATGPT_TOKEN_URL";

pub(super) const JWT_AUTH_CLAIM: &str = "https://api.openai.com/auth";
